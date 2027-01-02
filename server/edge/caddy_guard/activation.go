package transferguard

import (
	"errors"
	"net"
	"os"
	"path/filepath"
	"syscall"
)

func validateSocket(file *os.File) error {
	listening, err := syscall.GetsockoptInt(int(file.Fd()), syscall.SOL_SOCKET, syscall.SO_ACCEPTCONN)
	if err != nil || listening != 1 {
		return errors.New("expected a listening socket")
	}
	domain, err := syscall.GetsockoptInt(int(file.Fd()), syscall.SOL_SOCKET, syscall.SO_DOMAIN)
	if err != nil || domain != syscall.AF_INET {
		return errors.New("expected an IPv4 listener")
	}
	protocol, err := syscall.GetsockoptInt(int(file.Fd()), syscall.SOL_SOCKET, syscall.SO_PROTOCOL)
	if err != nil || protocol != syscall.IPPROTO_TCP {
		return errors.New("expected a TCP listener")
	}
	return nil
}

// StartActivated adopts the standalone manager's one listening TCP socket.
// The caller owns file. Only the guard holds the duplicate on success.
func (g *Guard) StartActivated(file *os.File) error {
	if file == nil || g.Listen != "127.0.0.1:18444" || !filepath.IsAbs(g.EdgeSocket) {
		return errors.New("invalid standalone transfer listener settings")
	}
	if err := validateSocket(file); err != nil {
		return err
	}
	listener, err := net.FileListener(file)
	if err != nil {
		return errors.New("cannot adopt transfer listener")
	}
	tcp, ok := listener.(*net.TCPListener)
	if !ok || tcp.Addr().String() != g.Listen {
		listener.Close()
		return errors.New("unexpected transfer endpoint")
	}
	g.listener = tcp
	g.done = make(chan struct{})
	go g.run()
	return nil
}
