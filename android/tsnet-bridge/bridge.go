package memophintsnet

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log"
	"net"
	"net/http"
	"net/http/httputil"
	"net/url"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"time"

	"tailscale.com/client/local"
	"tailscale.com/ipn"
	"tailscale.com/tailcfg"
	"tailscale.com/tsnet"
)

type StatusSnapshot struct {
	Installed     bool    `json:"installed"`
	Embedded      bool    `json:"embedded"`
	Running       bool    `json:"running"`
	BackendState  string  `json:"backend_state"`
	Phase         string  `json:"phase"`
	HTTPSReady    bool    `json:"https_ready"`
	CertError     string  `json:"cert_error,omitempty"`
	NeedsLogin    bool    `json:"needs_login"`
	AuthURL       string  `json:"auth_url"`
	DNSName       *string `json:"dns_name"`
	Mode          string  `json:"mode"`
	DesiredMode   string  `json:"desired_mode"`
	URL           *string `json:"url"`
	FunnelAllowed bool    `json:"funnel_allowed"`
	Port          *int    `json:"port"`
	FreePorts     []int   `json:"free_ports"`
	Error         string  `json:"error"`
}

type activeInstance struct {
	diagnostic *startupDiagnostic

	stateDir  string
	hostname  string
	targetURL string
	mode      string
	httpsPort int

	ctx    context.Context
	cancel context.CancelFunc
	srv    *tsnet.Server
	http   *http.Server
	ln     net.Listener
	done   chan struct{}
}

var (
	mu       sync.Mutex
	current  *activeInstance
	status   = defaultStatus()
	updateCh = make(chan struct{})
)

func notifyWaitersLocked() {
	close(updateCh)
	updateCh = make(chan struct{})
}

func defaultStatus() StatusSnapshot {
	return StatusSnapshot{
		Installed:     true,
		Embedded:      true,
		Running:       false,
		BackendState:  "Stopped",
		Phase:         "off",
		HTTPSReady:    false,
		NeedsLogin:    false,
		Mode:          "off",
		DesiredMode:   "off",
		FunnelAllowed: true,
		FreePorts:     []int{443, 8443, 10000},
	}
}

var (
	logAllowKeywords = []string{"cert", "acme", "tls", "funnel", "serve", "err", "warn", "fail", "derp", "control"}
	logDenyKeywords  = []string{"authkey", "tskey-", "lk_", "bearer", "token=", "password"}
)

func selectiveTsnetLogf(format string, args ...any) {
	msg := strings.TrimSpace(fmt.Sprintf(format, args...))
	if msg == "" {
		return
	}
	lower := strings.ToLower(msg)
	for _, deny := range logDenyKeywords {
		if strings.Contains(lower, deny) {
			return
		}
	}
	matched := false
	for _, kw := range logAllowKeywords {
		if strings.Contains(lower, kw) {
			matched = true
			break
		}
	}
	if !matched {
		return
	}
	runes := []rune(msg)
	if len(runes) > 400 {
		msg = string(runes[:400]) + "..."
	}
	log.Printf("memophin-tsnet: %s", msg)
}

func snapshotJSONLocked() string {
	b, err := json.Marshal(status)
	if err != nil {
		return `{"installed":true,"embedded":true,"running":false,"backend_state":"Error","phase":"error","https_ready":false,"mode":"off","desired_mode":"off","error":"marshal failed"}`
	}
	return string(b)
}

func StatusJSON() string {
	mu.Lock()
	defer mu.Unlock()
	return snapshotJSONLocked()
}

func NotifyNetworkChanged() {
	mu.Lock()
	inst := current
	mu.Unlock()
	if inst == nil || inst.srv == nil {
		return
	}
	sys := inst.srv.Sys()
	if sys == nil {
		return
	}
	if nm, ok := sys.NetMon.GetOK(); ok && nm != nil {
		nm.InjectEvent()
	}
}

func sanitizeHostname(hostname string) string {
	h := strings.ToLower(strings.TrimSpace(hostname))
	var b strings.Builder
	prevDash := false
	for _, r := range h {
		if (r >= 'a' && r <= 'z') || (r >= '0' && r <= '9') {
			b.WriteRune(r)
			prevDash = false
		} else if !prevDash && b.Len() > 0 {
			b.WriteByte('-')
			prevDash = true
		}
		if b.Len() >= 32 {
			break
		}
	}
	res := strings.Trim(b.String(), "-")
	if res == "" {
		return "memophin-phone"
	}
	return res
}

func normalizePort(mode string, httpsPort int) int {
	if httpsPort == 443 || httpsPort == 8443 || httpsPort == 10000 {
		return httpsPort
	}
	if mode == "serve" && httpsPort > 0 && httpsPort <= 65535 {
		return httpsPort
	}
	return 443
}

func formatPublicURL(dnsName string, port int) string {
	clean := strings.TrimSuffix(strings.TrimSpace(dnsName), ".")
	if clean == "" {
		return ""
	}
	if port == 443 {
		return "https://" + clean
	}
	return fmt.Sprintf("https://%s:%d", clean, port)
}

func Start(stateDir, hostname, targetURL, mode string, httpsPort int) (string, error) {
	return start(stateDir, hostname, targetURL, mode, httpsPort, false)
}

func StartDiagnostic(stateDir, hostname, targetURL, mode string, httpsPort int) (string, error) {
	return start(stateDir, hostname, targetURL, mode, httpsPort, true)
}

func start(stateDir, hostname, targetURL, mode string, httpsPort int, diagnose bool) (string, error) {
	mode = strings.ToLower(strings.TrimSpace(mode))
	if mode != "serve" && mode != "funnel" {
		return "", fmt.Errorf("unsupported mode: %s (expected serve or funnel)", mode)
	}
	stateDir = strings.TrimSpace(stateDir)
	if stateDir == "" {
		return "", errors.New("stateDir is required")
	}
	targetURL = strings.TrimSpace(targetURL)
	parsedTarget, err := url.Parse(targetURL)
	if err != nil || parsedTarget.Scheme == "" || parsedTarget.Host == "" {
		return "", fmt.Errorf("invalid targetURL: %s", targetURL)
	}
	cleanHost := sanitizeHostname(hostname)
	port := normalizePort(mode, httpsPort)

	var diagnostic *startupDiagnostic
	if diagnose {
		diagnostic = newDiagnostic(mode)
	}
	mkdirFailure := func(err error) {
		if diagnostic != nil {
			mu.Lock()
			diagnostic.failure(err)
			lastStartup = diagnostic
			mu.Unlock()
		}
	}
	if err := os.MkdirAll(stateDir, 0o700); err != nil {
		mkdirFailure(err)
		return "", fmt.Errorf("mkdir stateDir: %w", err)
	}
	for _, sub := range []string{"logs", "tmp", "cache", "config"} {
		dir := filepath.Join(stateDir, sub)
		if err := os.MkdirAll(dir, 0o700); err != nil {
			mkdirFailure(err)
			return "", fmt.Errorf("mkdir %s: %w", sub, err)
		}
	}
	_ = os.Setenv("TS_LOGS_DIR", filepath.Join(stateDir, "logs"))
	_ = os.Setenv("TMPDIR", filepath.Join(stateDir, "tmp"))
	_ = os.Setenv("XDG_CACHE_HOME", filepath.Join(stateDir, "cache"))
	_ = os.Setenv("XDG_CONFIG_HOME", filepath.Join(stateDir, "config"))
	if home := os.Getenv("HOME"); home == "" || home == "/" {
		_ = os.Setenv("HOME", stateDir)
	}

	mu.Lock()
	if current != nil &&
		current.stateDir == stateDir &&
		current.hostname == cleanHost &&
		current.targetURL == targetURL &&
		current.mode == mode &&
		current.httpsPort == port {
		out := snapshotJSONLocked()
		mu.Unlock()
		return out, nil
	}
	lastStartup = diagnostic
	prev := current
	current = nil
	status = defaultStatus()
	status.BackendState = "Starting"
	status.Phase = "connecting"
	status.HTTPSReady = false
	status.CertError = ""
	status.DesiredMode = mode
	status.FunnelAllowed = true
	notifyWaitersLocked()
	mu.Unlock()

	if prev != nil {
		shutdownInstance(prev)
	}

	ctx, cancel := context.WithCancel(context.Background())
	srv := &tsnet.Server{
		Dir:      stateDir,
		Hostname: cleanHost,
		Logf:     selectiveTsnetLogf,
		// Always silence tsnet's default user logger because it can print one-time auth URLs.
		UserLogf: func(string, ...any) {},
	}
	if diagnostic != nil {
		srv.Logf = func(string, ...any) {}
	}
	inst := &activeInstance{
		diagnostic: diagnostic,

		stateDir:  stateDir,
		hostname:  cleanHost,
		targetURL: targetURL,
		mode:      mode,
		httpsPort: port,
		ctx:       ctx,
		cancel:    cancel,
		srv:       srv,
		done:      make(chan struct{}),
	}

	mu.Lock()
	current = inst
	mu.Unlock()

	go runInstance(inst, parsedTarget)

	// Wait briefly (up to 4s) for NeedsLogin auth_url, active listener, or startup error.
	deadline := time.NewTimer(4 * time.Second)
	defer deadline.Stop()
	for {
		mu.Lock()
		if current != inst {
			out := snapshotJSONLocked()
			mu.Unlock()
			return out, nil
		}
		ready := status.Mode == mode || status.AuthURL != "" || status.Error != ""
		ch := updateCh
		out := snapshotJSONLocked()
		mu.Unlock()
		if ready {
			return out, nil
		}
		select {
		case <-ch:
		case <-deadline.C:
			return out, nil
		}
	}
}

func Stop() string {
	mu.Lock()
	prev := current
	current = nil
	status = defaultStatus()
	notifyWaitersLocked()
	mu.Unlock()
	if prev != nil {
		if err := shutdownInstance(prev); err != nil {
			mu.Lock()
			status.Error = err.Error()
			notifyWaitersLocked()
			mu.Unlock()
		}
	}
	return StatusJSON()
}

func shutdownInstance(inst *activeInstance) error {
	inst.cancel()
	mu.Lock()
	httpSrv := inst.http
	ln := inst.ln
	srv := inst.srv
	mu.Unlock()

	var timedOut bool
	if httpSrv != nil {
		ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
		_ = httpSrv.Shutdown(ctx)
		cancel()
		_ = httpSrv.Close()
	}
	if ln != nil {
		_ = ln.Close()
	}
	if srv != nil {
		closeDone := make(chan struct{})
		go func() {
			defer close(closeDone)
			_ = srv.Close()
		}()
		select {
		case <-closeDone:
		case <-time.After(3 * time.Second):
			timedOut = true
			log.Printf("memophin-tsnet: srv.Close timed out after 3s")
		}
	}
	select {
	case <-inst.done:
	case <-time.After(3 * time.Second):
		timedOut = true
	}
	if timedOut {
		return errors.New("stop_failed: tsnet close timed out")
	}
	return nil
}

func isCurrent(inst *activeInstance) bool {
	mu.Lock()
	defer mu.Unlock()
	return current == inst
}

func setError(inst *activeInstance, err error, funnelDenied bool) {
	mu.Lock()
	defer mu.Unlock()
	if current != inst {
		return
	}
	if inst.diagnostic != nil {
		inst.diagnostic.failure(err)
	}
	status.Error = err.Error()
	if funnelDenied {
		status.FunnelAllowed = false
	}
	status.Running = false
	status.Mode = "off"
	status.Phase = "error"
	status.HTTPSReady = false
	notifyWaitersLocked()
}

func (inst *activeInstance) logf(format string, args ...any) {
	if inst.diagnostic == nil {
		log.Printf(format, args...)
	}
}

func runInstance(inst *activeInstance, target *url.URL) {
	defer close(inst.done)
	defer func() {
		if r := recover(); r != nil {
			inst.logf("memophin-tsnet runInstance panic: %v", r)
			setError(inst, fmt.Errorf("tsnet panic: %v", r), false)
		}
	}()
	if err := inst.srv.Start(); err != nil {
		setError(inst, fmt.Errorf("tsnet start failed: %w", err), false)
		return
	}
	lc, err := inst.srv.LocalClient()
	if err != nil {
		setError(inst, fmt.Errorf("tsnet local client failed: %w", err), false)
		return
	}
	watcher, err := lc.WatchIPNBus(inst.ctx, ipn.NotifyInitialState|ipn.NotifyInitialStatus)
	if err != nil {
		setError(inst, fmt.Errorf("watch ipn bus failed: %w", err), false)
		return
	}
	defer watcher.Close()

	listenerStarted := false
	for {
		n, err := watcher.Next()
		if err != nil {
			if inst.ctx.Err() != nil {
				return
			}
			setError(inst, fmt.Errorf("ipn bus stopped: %w", err), false)
			return
		}
		if !isCurrent(inst) {
			return
		}

		mu.Lock()
		if inst.diagnostic != nil {
			inst.diagnostic.observe(&n)
		}
		changed := false
		if n.State != nil {
			nextState := n.State.String()
			if status.BackendState != nextState {
				status.BackendState = nextState
				changed = true
			}
			needsLogin := *n.State == ipn.NeedsLogin || *n.State == ipn.NeedsMachineAuth
			if status.NeedsLogin != needsLogin {
				status.NeedsLogin = needsLogin
				changed = true
			}
			if *n.State == ipn.Running {
				status.Running = true
				status.NeedsLogin = false
				if status.AuthURL != "" {
					status.AuthURL = ""
				}
				if status.Phase != "provisioning_https" && status.Phase != "ready" && status.Phase != "error" {
					status.Phase = "starting_tunnel"
					status.HTTPSReady = false
				}
				changed = true
			} else if needsLogin {
				status.Running = false
				status.Phase = "needs_login"
				status.HTTPSReady = false
				changed = true
			} else if *n.State == ipn.Starting {
				if status.Phase != "provisioning_https" && status.Phase != "ready" && status.Phase != "error" {
					status.Phase = "connecting"
					status.HTTPSReady = false
					changed = true
				}
			} else if *n.State == ipn.Stopped || *n.State == ipn.NoState {
				if status.Running || status.HTTPSReady {
					status.Running = false
					status.HTTPSReady = false
					changed = true
				}
			}
		}
		if n.BrowseToURL != nil && *n.BrowseToURL != "" && status.AuthURL != *n.BrowseToURL {
			status.AuthURL = *n.BrowseToURL
			status.NeedsLogin = true
			status.Phase = "needs_login"
			status.HTTPSReady = false
			status.Error = ""
			changed = true
		}
		if n.InitialStatus != nil && n.InitialStatus.Self != nil {
			self := n.InitialStatus.Self
			dns := strings.TrimSuffix(self.DNSName, ".")
			if dns != "" {
				status.DNSName = &dns
				changed = true
			}
			if len(self.Capabilities) > 0 {
				allowed := slices.Contains(self.Capabilities, tailcfg.NodeAttrFunnel)
				status.FunnelAllowed = allowed
				changed = true
			}
		}
		if n.ErrMessage != nil && *n.ErrMessage != "" && status.Error != *n.ErrMessage {
			status.Error = *n.ErrMessage
			changed = true
		}
		isRunning := status.BackendState == "Running"
		if changed {
			notifyWaitersLocked()
		}
		mu.Unlock()

		if isRunning && !listenerStarted {
			listenerStarted = true
			go startProxy(inst, lc, target)
		}
	}
}

func startProxy(inst *activeInstance, lc *local.Client, target *url.URL) {
	defer func() {
		if r := recover(); r != nil {
			inst.logf("memophin-tsnet startProxy panic: %v", r)
			setError(inst, fmt.Errorf("tsnet proxy panic: %v", r), false)
		}
	}()
	ctx, cancel := context.WithTimeout(inst.ctx, 15*time.Second)
	st, err := lc.StatusWithoutPeers(ctx)
	cancel()
	if err != nil {
		setError(inst, fmt.Errorf("failed to read tsnet status: %w", err), false)
		return
	}
	dnsName := ""
	funnelAllowed := true
	if st != nil && st.Self != nil {
		dnsName = strings.TrimSuffix(st.Self.DNSName, ".")
		if len(st.Self.Capabilities) > 0 {
			funnelAllowed = slices.Contains(st.Self.Capabilities, tailcfg.NodeAttrFunnel)
		}
	}

	mu.Lock()
	if current != inst {
		mu.Unlock()
		return
	}
	if dnsName != "" {
		status.DNSName = &dnsName
	}
	status.FunnelAllowed = funnelAllowed
	status.Phase = "starting_tunnel"
	status.HTTPSReady = false
	notifyWaitersLocked()
	mu.Unlock()

	if inst.mode == "funnel" && !funnelAllowed {
		setError(inst, errors.New("Funnel is not enabled for this node in your Tailscale admin policy"), true)
		return
	}

	addr := fmt.Sprintf(":%d", inst.httpsPort)
	var ln net.Listener
	if inst.mode == "funnel" {
		ln, err = inst.srv.ListenFunnel("tcp", addr)
	} else {
		ln, err = inst.srv.ListenTLS("tcp", addr)
	}
	if err != nil {
		lower := strings.ToLower(err.Error())
		denied := inst.mode == "funnel" && (strings.Contains(lower, "funnel") || strings.Contains(lower, "capab") || strings.Contains(lower, "policy"))
		setError(inst, fmt.Errorf("listen %s %s failed: %w", inst.mode, addr, err), denied)
		return
	}

	proxy := &httputil.ReverseProxy{
		Rewrite: func(pr *httputil.ProxyRequest) {
			// Strip client-spoofed forwarding headers first so the backend
			// never mistakes a proxied request for a loopback owner request.
			pr.Out.Header.Del("X-Forwarded-For")
			pr.Out.Header.Del("X-Forwarded-Host")
			pr.Out.Header.Del("X-Forwarded-Proto")
			pr.Out.Header.Del("X-Real-Ip")
			pr.Out.Header.Del("Forwarded")
			pr.Out.Header.Del("Tailscale-User-Login")
			pr.Out.Header.Del("Tailscale-Funnel-Request")

			pr.SetURL(target)
			peerHost := pr.In.RemoteAddr
			if h, _, splitErr := net.SplitHostPort(pr.In.RemoteAddr); splitErr == nil && h != "" {
				peerHost = h
			}
			if peerHost != "" {
				pr.Out.Header.Set("X-Forwarded-For", peerHost)
			}
			pr.Out.Header.Set("X-Forwarded-Proto", "https")
			fwdHost := dnsName
			if fwdHost == "" {
				fwdHost = pr.In.Host
			}
			if fwdHost != "" {
				pr.Out.Header.Set("X-Forwarded-Host", fwdHost)
				pr.Out.Host = fwdHost
			}
			if inst.mode == "funnel" {
				pr.Out.Header.Set("Tailscale-Funnel-Request", "1")
			}
		},
		FlushInterval: -1,
	}

	httpSrv := &http.Server{
		Handler:           proxy,
		ReadHeaderTimeout: 15 * time.Second,
	}

	mu.Lock()
	if current != inst {
		mu.Unlock()
		_ = ln.Close()
		return
	}
	inst.ln = ln
	inst.http = httpSrv
	portCopy := inst.httpsPort
	status.Port = &portCopy
	status.Mode = inst.mode
	status.Running = true
	status.Phase = "provisioning_https"
	status.HTTPSReady = false
	status.CertError = ""
	status.NeedsLogin = false
	status.AuthURL = ""
	status.Error = ""
	if pub := formatPublicURL(dnsName, inst.httpsPort); pub != "" {
		status.URL = &pub
	}
	notifyWaitersLocked()
	mu.Unlock()

	go func() {
		if err := httpSrv.Serve(ln); err != nil && !errors.Is(err, http.ErrServerClosed) {
			if inst.ctx.Err() == nil {
				setError(inst, fmt.Errorf("proxy server exited: %w", err), false)
			}
		}
	}()

	go verifyHTTPSCert(inst, lc, dnsName)
}

func verifyHTTPSCert(inst *activeInstance, lc *local.Client, dnsName string) {
	defer func() {
		if r := recover(); r != nil {
			inst.logf("memophin-tsnet verifyHTTPSCert panic: %v", r)
			setError(inst, fmt.Errorf("cert verify panic: %v", r), false)
		}
	}()

	backoffs := []time.Duration{
		1 * time.Second,
		2 * time.Second,
		3 * time.Second,
		5 * time.Second,
	}
	deadline := time.Now().Add(150 * time.Second)
	var lastErr error
	attempt := 0

	for {
		if inst.ctx.Err() != nil || !isCurrent(inst) {
			return
		}
		attempt++

		if dnsName == "" {
			stCtx, stCancel := context.WithTimeout(inst.ctx, 10*time.Second)
			st, stErr := lc.StatusWithoutPeers(stCtx)
			stCancel()
			if stErr == nil && st != nil && st.Self != nil {
				dnsName = strings.TrimSuffix(st.Self.DNSName, ".")
				if dnsName != "" {
					mu.Lock()
					if current == inst {
						dnsCopy := dnsName
						status.DNSName = &dnsCopy
						if pub := formatPublicURL(dnsName, inst.httpsPort); pub != "" {
							status.URL = &pub
						}
						notifyWaitersLocked()
					}
					mu.Unlock()
				}
			}
		}

		if dnsName == "" {
			lastErr = errors.New("MagicDNS 域名尚未分配")
			inst.logf("memophin-tsnet: cert check for <pending> (attempt %d): %v", attempt, lastErr)
		} else {
			certCtx, certCancel := context.WithTimeout(inst.ctx, 90*time.Second)
			_, _, err := lc.CertPair(certCtx, dnsName)
			certCancel()
			if inst.ctx.Err() != nil || !isCurrent(inst) {
				return
			}
			if err == nil {
				inst.logf("memophin-tsnet: cert check for %s (attempt %d): ready", dnsName, attempt)
				mu.Lock()
				if current != inst {
					mu.Unlock()
					return
				}
				status.HTTPSReady = true
				status.Phase = "ready"
				status.CertError = ""
				status.Error = ""
				if pub := formatPublicURL(dnsName, inst.httpsPort); pub != "" {
					status.URL = &pub
				}
				notifyWaitersLocked()
				mu.Unlock()
				return
			}
			lastErr = err
			inst.logf("memophin-tsnet: cert check for %s (attempt %d): failed: %v", dnsName, attempt, err)
		}

		remaining := time.Until(deadline)
		if remaining <= 0 {
			break
		}

		mu.Lock()
		if current != inst {
			mu.Unlock()
			return
		}
		status.CertError = lastErr.Error()
		status.HTTPSReady = false
		status.Phase = "provisioning_https"
		notifyWaitersLocked()
		mu.Unlock()

		wait := backoffs[len(backoffs)-1]
		if attempt-1 < len(backoffs) {
			wait = backoffs[attempt-1]
		}
		if wait > remaining {
			wait = remaining
		}
		timer := time.NewTimer(wait)
		select {
		case <-inst.ctx.Done():
			timer.Stop()
			return
		case <-timer.C:
		}
	}

	if inst.ctx.Err() != nil || !isCurrent(inst) {
		return
	}
	if lastErr == nil {
		lastErr = errors.New("cert provisioning timed out")
	}
	mu.Lock()
	if current != inst {
		mu.Unlock()
		return
	}
	status.HTTPSReady = false
	status.Phase = "error"
	status.CertError = lastErr.Error()
	status.Error = fmt.Sprintf("HTTPS 证书未就绪: %v", lastErr)
	notifyWaitersLocked()
	mu.Unlock()
}
