//go:build android

package memophintsnet

/*
#include <arpa/inet.h>
#include <ifaddrs.h>
#include <net/if.h>
#include <netinet/in.h>
#include <stdlib.h>
#include <sys/socket.h>

static int ts_getifaddrs(struct ifaddrs **out) {
	return getifaddrs(out);
}

static void ts_freeifaddrs(struct ifaddrs *p) {
	freeifaddrs(p);
}

static struct ifaddrs *ts_next(struct ifaddrs *p) {
	return p->ifa_next;
}

static const char *ts_name(struct ifaddrs *p) {
	return p->ifa_name ? p->ifa_name : "";
}

static unsigned int ts_flags(struct ifaddrs *p) {
	return p->ifa_flags;
}

static int ts_family(struct ifaddrs *p) {
	return p->ifa_addr ? p->ifa_addr->sa_family : AF_UNSPEC;
}

static int ts_ip4(struct ifaddrs *p, unsigned char *ip, unsigned char *mask) {
	if (!p->ifa_addr || p->ifa_addr->sa_family != AF_INET) return 0;
	struct sockaddr_in *a = (struct sockaddr_in *)p->ifa_addr;
	unsigned char *src = (unsigned char *)&a->sin_addr;
	for (int i = 0; i < 4; i++) ip[i] = src[i];
	if (p->ifa_netmask && p->ifa_netmask->sa_family == AF_INET) {
		struct sockaddr_in *m = (struct sockaddr_in *)p->ifa_netmask;
		unsigned char *ms = (unsigned char *)&m->sin_addr;
		for (int i = 0; i < 4; i++) mask[i] = ms[i];
	} else {
		for (int i = 0; i < 4; i++) mask[i] = 0xff;
	}
	return 1;
}

static int ts_ip6(struct ifaddrs *p, unsigned char *ip, unsigned char *mask) {
	if (!p->ifa_addr || p->ifa_addr->sa_family != AF_INET6) return 0;
	struct sockaddr_in6 *a = (struct sockaddr_in6 *)p->ifa_addr;
	unsigned char *src = (unsigned char *)&a->sin6_addr;
	for (int i = 0; i < 16; i++) ip[i] = src[i];
	if (p->ifa_netmask && p->ifa_netmask->sa_family == AF_INET6) {
		struct sockaddr_in6 *m = (struct sockaddr_in6 *)p->ifa_netmask;
		unsigned char *ms = (unsigned char *)&m->sin6_addr;
		for (int i = 0; i < 16; i++) mask[i] = ms[i];
	} else {
		for (int i = 0; i < 16; i++) mask[i] = 0xff;
	}
	return 1;
}
*/
import "C"

import (
	"encoding/json"
	"errors"
	"fmt"
	"maps"
	"net"
	"net/http"
	"os"
	"strings"
	"time"
	"unsafe"

	"tailscale.com/ipn/ipnlocal"
	"tailscale.com/ipn/localapi"
	"tailscale.com/net/netmon"
	"tailscale.com/tsweb"
)

func init() {
	// Disable Tailscale logtail telemetry and background logpolicy interface probing.
	_ = os.Setenv("TS_NO_LOGS_NO_SUPPORT", "true")
	// Ensure Go's crypto/x509 can verify Let's Encrypt / Tailscale ACME chains on Android.
	if os.Getenv("SSL_CERT_DIR") == "" {
		if info, err := os.Stat("/system/etc/security/cacerts"); err == nil && info.IsDir() {
			_ = os.Setenv("SSL_CERT_DIR", "/system/etc/security/cacerts")
		}
	}
	// Android 11+ SELinux blocks NETLINK_ROUTE for untrusted_app, causing
	// net.Interfaces() to fail with "netlinkrib: permission denied".
	// Bionic's getifaddrs(3) uses ioctl(SIOCGIFCONF), which is permitted.
	netmon.RegisterInterfaceGetter(androidSafeInterfaces)
	// tailscale.com/ipn/localapi excludes cert.go on Android (`!android`) even
	// though feature/acme is linked in via tsnet. Register the cert handlers
	// here using exported LocalBackend methods so ListenFunnel/CertPair work.
	localapi.Register("cert/", serveAndroidCert)
	localapi.Register("cert-status/", serveAndroidCertStatus)
}

func serveAndroidCertStatus(h *localapi.Handler, w http.ResponseWriter, r *http.Request) {
	if !h.PermitRead {
		http.Error(w, "cert status access denied", http.StatusForbidden)
		return
	}
	domain, ok := strings.CutPrefix(r.URL.Path, "/localapi/v0/cert-status/")
	if !ok {
		http.Error(w, "internal handler config wired wrong", http.StatusInternalServerError)
		return
	}
	info, err := h.LocalBackend().CertStatus(domain)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	w.Header().Set("Content-Type", "application/json")
	_ = json.NewEncoder(w).Encode(info)
}

func serveAndroidCert(h *localapi.Handler, w http.ResponseWriter, r *http.Request) {
	if !h.PermitWrite && !h.PermitCert {
		http.Error(w, "cert access denied", http.StatusForbidden)
		return
	}
	domain, ok := strings.CutPrefix(r.URL.Path, "/localapi/v0/cert/")
	if !ok {
		http.Error(w, "internal handler config wired wrong", http.StatusInternalServerError)
		return
	}
	var minValidity time.Duration
	if minValidityStr := r.URL.Query().Get("min_validity"); minValidityStr != "" {
		var err error
		minValidity, err = time.ParseDuration(minValidityStr)
		if err != nil {
			http.Error(w, fmt.Sprintf("invalid validity parameter: %v", err), http.StatusBadRequest)
			return
		}
	}
	pair, err := h.LocalBackend().GetCertPEMWithValidity(r.Context(), domain, minValidity)
	if err != nil {
		if hs, ok := errors.AsType[tsweb.HTTPStatuser](err); ok {
			resp := hs.HTTPStatus()
			maps.Copy(w.Header(), resp.Header)
			http.Error(w, resp.Msg, resp.Code)
			return
		}
		http.Error(w, fmt.Sprint(err), http.StatusInternalServerError)
		return
	}
	serveAndroidKeyPair(w, r, pair)
}

func serveAndroidKeyPair(w http.ResponseWriter, r *http.Request, p *ipnlocal.TLSCertKeyPair) {
	w.Header().Set("Content-Type", "text/plain")
	switch r.URL.Query().Get("type") {
	case "", "crt", "cert":
		_, _ = w.Write(p.CertPEM)
	case "key":
		_, _ = w.Write(p.KeyPEM)
	case "pair":
		_, _ = w.Write(p.KeyPEM)
		_, _ = w.Write(p.CertPEM)
	default:
		http.Error(w, `invalid type; want "cert" (default), "key", or "pair"`, http.StatusBadRequest)
	}
}

func androidSafeInterfaces() ([]netmon.Interface, error) {
	var head *C.struct_ifaddrs
	if rc := C.ts_getifaddrs(&head); rc != 0 {
		return nil, fmt.Errorf("getifaddrs failed: %d", int(rc))
	}
	defer C.ts_freeifaddrs(head)

	type agg struct {
		iface net.Interface
		addrs []net.Addr
	}
	byName := make(map[string]*agg)
	var order []string
	nextIdx := 1

	for cur := head; cur != nil; cur = C.ts_next(cur) {
		name := C.GoString(C.ts_name(cur))
		if name == "" {
			continue
		}
		entry, ok := byName[name]
		if !ok {
			idx := int(C.if_nametoindex(C.ts_name(cur)))
			if idx <= 0 {
				idx = nextIdx
				nextIdx++
			}
			rawFlags := uint(C.ts_flags(cur))
			var flags net.Flags
			if rawFlags&C.IFF_UP != 0 {
				flags |= net.FlagUp
			}
			if rawFlags&C.IFF_BROADCAST != 0 {
				flags |= net.FlagBroadcast
			}
			if rawFlags&C.IFF_LOOPBACK != 0 {
				flags |= net.FlagLoopback
			}
			if rawFlags&C.IFF_POINTOPOINT != 0 {
				flags |= net.FlagPointToPoint
			}
			if rawFlags&C.IFF_MULTICAST != 0 {
				flags |= net.FlagMulticast
			}
			if rawFlags&C.IFF_RUNNING != 0 {
				flags |= net.FlagRunning
			}
			entry = &agg{
				iface: net.Interface{
					Index: idx,
					Name:  name,
					Flags: flags,
					MTU:   1500,
				},
			}
			byName[name] = entry
			order = append(order, name)
		}

		fam := int(C.ts_family(cur))
		switch fam {
		case C.AF_INET:
			ip := make([]byte, 4)
			mask := make([]byte, 4)
			if C.ts_ip4(cur, (*C.uchar)(unsafe.Pointer(&ip[0])), (*C.uchar)(unsafe.Pointer(&mask[0]))) != 0 {
				entry.addrs = append(entry.addrs, &net.IPNet{
					IP:   net.IP(ip),
					Mask: net.IPMask(mask),
				})
			}
		case C.AF_INET6:
			ip := make([]byte, 16)
			mask := make([]byte, 16)
			if C.ts_ip6(cur, (*C.uchar)(unsafe.Pointer(&ip[0])), (*C.uchar)(unsafe.Pointer(&mask[0]))) != 0 {
				entry.addrs = append(entry.addrs, &net.IPNet{
					IP:   net.IP(ip),
					Mask: net.IPMask(mask),
				})
			}
		}
	}

	out := make([]netmon.Interface, 0, len(order))
	for _, name := range order {
		e := byName[name]
		ifaceCopy := e.iface
		out = append(out, netmon.Interface{
			Interface: &ifaceCopy,
			AltAddrs:  e.addrs,
		})
	}
	return out, nil
}
