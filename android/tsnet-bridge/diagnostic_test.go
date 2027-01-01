package memophintsnet

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"tailscale.com/ipn"
	"tailscale.com/ipn/ipnstate"
)

func TestFunnelStartupEvents(t *testing.T) {
	for _, tc := range []struct {
		name       string
		key, login bool
		next       ipn.State
	}{
		{"resume", true, false, ipn.Running},
		{"login", false, true, ipn.NeedsLogin},
		{"reauthorize", true, true, ipn.NeedsLogin},
		{"approval", true, false, ipn.NeedsMachineAuth},
	} {
		t.Run(tc.name, func(t *testing.T) {
			d := newDiagnostic("funnel")
			d.observe(&ipn.Notify{State: new(ipn.Starting), InitialStatus: &ipnstate.Status{HaveNodeKey: tc.key}})
			event := ipn.Notify{State: &tc.next}
			if tc.login {
				event.BrowseToURL = new("private-marker")
			}
			d.observe(&event)
			if d.Initial != "Starting" || d.Latest != tc.next.String() || d.LoginEvent != tc.login ||
				d.RunningWithoutLogin != (tc.next == ipn.Running) || d.InitialNodeKey != map[bool]string{true: "present", false: "absent"}[tc.key] {
				t.Fatal(d)
			}
			if tc.login {
				d.observe(&ipn.Notify{State: new(ipn.Running)})
				if !d.LoginEvent || d.RunningWithoutLogin {
					t.Fatal(d)
				}
			}
		})
	}
}

func TestDiagnosticAllowlist(t *testing.T) {
	defer func() { lastStartup = nil }()
	d := newDiagnostic("funnel")
	lastStartup = d
	const private = "private-marker"
	d.observe(&ipn.Notify{State: new(ipn.NeedsLogin), BrowseToURL: new(private), ErrMessage: new(private),
		InitialStatus: &ipnstate.Status{BackendState: private, AuthURL: private, Self: &ipnstate.PeerStatus{DNSName: private, HostName: private}}})
	if StartupDiagnosticJSON() != `{"mode":"funnel","initial":"NeedsLogin","initial_node_key":"absent","latest":"NeedsLogin","login_event":true,"running_without_login":false,"error":"unknown"}` {
		t.Fatal("unexpected diagnostic fields")
	}
	for op, want := range map[string]string{"read": "read", "write": "write", "open": "unknown", private: "unknown"} {
		d.failure(fmt.Errorf("wrapped: %w", &os.PathError{Op: op, Path: private, Err: errors.New(private)}))
		if d.Error != want || strings.Contains(StartupDiagnosticJSON(), private) {
			t.Fatal("error classification")
		}
	}
}

func TestOffToFunnelReplacesSnapshot(t *testing.T) {
	defer func() { lastStartup = nil }()
	if status.Mode != "off" || StartupDiagnosticJSON() != "null" {
		t.Fatal("unexpected initial state")
	}
	// Force a directory error before any tsnet or network activity.
	dir := filepath.Join(t.TempDir(), "blocked")
	if err := os.WriteFile(dir, nil, 0600); err != nil {
		t.Fatal(err)
	}
	for _, mode := range []string{"funnel", "serve"} {
		if _, err := StartDiagnostic(dir, "phone", "http://127.0.0.1", mode, 443); err == nil {
			t.Fatal("expected mkdir error")
		}
		if lastStartup.Mode != mode || lastStartup.InitialNodeKey != "unknown" || lastStartup.Error != "write" || lastStartup.LoginEvent {
			t.Fatal(lastStartup)
		}
		lastStartup.LoginEvent = true
	}
}
