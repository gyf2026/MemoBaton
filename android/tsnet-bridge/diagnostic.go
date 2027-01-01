package memophintsnet

import (
	"encoding/json"
	"errors"
	"os"

	"tailscale.com/ipn"
)

// Only the isolated APK opts in. Keep one snapshot under mu, separate from
// StatusJSON, preferences and logs. Never retain a Notify or an error.
type startupDiagnostic struct {
	Mode                string `json:"mode"`
	Initial             string `json:"initial"`
	InitialNodeKey      string `json:"initial_node_key"`
	Latest              string `json:"latest"`
	LoginEvent          bool   `json:"login_event"`
	RunningWithoutLogin bool   `json:"running_without_login"`
	Error               string `json:"error"`
}

var lastStartup *startupDiagnostic

func newDiagnostic(mode string) *startupDiagnostic {
	return &startupDiagnostic{Mode: mode, Initial: "unknown", InitialNodeKey: "unknown", Latest: "unknown", Error: "none_observed"}
}

// HaveNodeKey describes the active profile at the first callback. It cannot
// establish continuity with a particular node from the previous process.
func (d *startupDiagnostic) observe(n *ipn.Notify) {
	if n.BrowseToURL != nil && *n.BrowseToURL != "" {
		d.LoginEvent = true
	}
	if n.InitialStatus != nil && d.InitialNodeKey == "unknown" {
		d.InitialNodeKey = "absent"
		if n.InitialStatus.HaveNodeKey {
			d.InitialNodeKey = "present"
		}
	}
	if n.State != nil {
		switch *n.State {
		case ipn.NoState, ipn.Stopped, ipn.Starting, ipn.NeedsLogin, ipn.NeedsMachineAuth, ipn.Running, ipn.InUseOtherUser:
			d.Latest = n.State.String()
		default:
			d.Latest = "other"
		}
		if d.Initial == "unknown" {
			d.Initial = d.Latest
		}
		if *n.State == ipn.Running && !d.LoginEvent {
			d.RunningWithoutLogin = true
		}
	}
	if n.ErrMessage != nil && *n.ErrMessage != "" && d.Error == "none_observed" {
		d.Error = "unknown"
	}
}

// Only classify operations exposed by typed errors. An open failure or
// backend error string does not tell us whether this was a read or write.
func (d *startupDiagnostic) failure(err error) {
	var path *os.PathError
	var link *os.LinkError
	switch {
	case errors.As(err, &path):
		switch path.Op {
		case "read", "readdir":
			d.Error = "read"
		case "write", "mkdir", "sync", "truncate":
			d.Error = "write"
		default:
			d.Error = "unknown"
		}
	case errors.As(err, &link) && link.Op == "rename":
		d.Error = "write"
	default:
		d.Error = "unknown"
	}
}

func StartupDiagnosticJSON() string {
	mu.Lock()
	defer mu.Unlock()
	b, _ := json.Marshal(lastStartup)
	return string(b)
}
