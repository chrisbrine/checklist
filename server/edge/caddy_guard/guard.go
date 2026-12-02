// Package transferguard registers the dedicated Checklist object listener in Caddy.
// It transfers ownership of the TCP descriptor before reading or writing any bytes.
package transferguard

import (
	"context"
	"errors"
	"net"
	"path/filepath"
	"syscall"
	"time"

	"github.com/caddyserver/caddy/v2"
)

func init() {
	caddy.RegisterModule(Guard{})
}

// Guard is a Caddy JSON app. Listen must be a dedicated address on the object
// origin. No Caddy HTTP servers or listener wrappers run on this listener.
type Guard struct {
	Listen     string `json:"listen"`
	EdgeSocket string `json:"edge_socket"`
	listener   net.Listener
	done       chan struct{}
}

func (Guard) CaddyModule() caddy.ModuleInfo {
	return caddy.ModuleInfo{
		ID:  "checklist_transfer_guard",
		New: func() caddy.Module { return new(Guard) },
	}
}

func (g *Guard) Start() error {
	address, err := caddy.ParseNetworkAddress(g.Listen)
	if err != nil || address.Network != "tcp" || address.StartPort == 0 || address.StartPort != address.EndPort {
		return errors.New("Checklist object listener requires a dedicated IP and port")
	}
	ip := net.ParseIP(address.Host)
	if ip == nil || ip.IsUnspecified() {
		return errors.New("Checklist object listener requires a dedicated IP and port")
	}
	if !filepath.IsAbs(g.EdgeSocket) {
		return errors.New("Checklist transfer socket requires an absolute path")
	}
	// Caddy starts the new configuration before closing the old one. Its listener
	// API keeps an unchanged address available through the handover.
	bound, err := address.Listen(context.Background(), 0, net.ListenConfig{})
	if err != nil {
		return errors.New("Checklist object listener unavailable")
	}
	listener, ok := bound.(net.Listener)
	if !ok {
		return errors.New("Checklist object listener is not TCP")
	}
	g.listener = listener
	g.done = make(chan struct{})
	go g.run()
	return nil
}

func (g *Guard) run() {
	defer close(g.done)
	for {
		client, err := g.listener.Accept()
		if err != nil {
			return
		}
		// One short control handoff in flight. Client bytes never enter a Go buffer.
		handoff(client, g.EdgeSocket)
		client.Close()
	}
}

func handoff(client net.Conn, socket string) {
	deadline := time.Now().Add(250 * time.Millisecond)
	dial := net.Dialer{Deadline: deadline}
	control, err := dial.DialContext(context.Background(), "unix", socket)
	if err != nil {
		return
	}
	defer control.Close()
	channel, ok := control.(*net.UnixConn)
	if !ok || channel.SetWriteDeadline(deadline) != nil {
		return
	}
	conn, ok := client.(*net.TCPConn)
	if !ok {
		return
	}
	raw, err := conn.SyscallConn()
	if err != nil {
		return
	}
	// Control keeps the source descriptor live through sendmsg. Caddy closes
	// its reference before accepting another client. No fallback endpoint exists.
	_ = raw.Control(func(fd uintptr) {
		_, _, _ = channel.WriteMsgUnix([]byte{1}, syscall.UnixRights(int(fd)), nil)
	})
}

func (g *Guard) Stop() error {
	err := g.listener.Close()
	<-g.done
	return err
}

var _ caddy.App = (*Guard)(nil)
