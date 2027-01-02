package transferguard

import (
	"context"
	"errors"
	"net"
	"os"
	"syscall"
	"testing"
)

func TestActivationRefusesOtherPortsAndNonListeners(t *testing.T) {
	g := Guard{Listen: "127.0.0.1:18444", EdgeSocket: "/run/checklist/handoff"}
	if g.StartActivated(nil) == nil {
		t.Fatal("missing descriptor accepted")
	}
	file, err := os.Open(os.DevNull)
	if err != nil {
		t.Fatal(err)
	}
	defer file.Close()
	if g.StartActivated(file) == nil {
		t.Fatal("non-listener accepted")
	}
	bound, err := net.ListenTCP("tcp4", &net.TCPAddr{IP: net.IPv4(127, 0, 0, 1)})
	if err != nil {
		t.Fatal(err)
	}
	defer bound.Close()
	other, err := bound.File()
	if err != nil {
		t.Fatal(err)
	}
	defer other.Close()
	if bound.Addr().String() == g.Listen {
		t.Skip("kernel allocated the pilot port")
	}
	if g.StartActivated(other) == nil {
		t.Fatal("wrong port accepted")
	}
	g.Listen = bound.Addr().String()
	if g.StartActivated(other) == nil {
		t.Fatal("unapproved origin accepted")
	}
}

func TestActivatedListenerSurvivesGuardRestart(t *testing.T) {
	guard := Guard{Listen: "127.0.0.1:18444", EdgeSocket: "/run/checklist-guard/socket"}
	var cfg net.ListenConfig
	cfg.SetMultipathTCP(false)
	bound, err := cfg.Listen(context.Background(), "tcp4", guard.Listen)
	if err != nil {
		if errors.Is(err, syscall.EADDRINUSE) {
			t.Skip("pilot port is already in use")
		}
		t.Fatal(err)
	}
	defer bound.Close()
	file, err := bound.(*net.TCPListener).File()
	if err != nil {
		t.Fatal(err)
	}
	defer file.Close()
	for range 2 {
		if err := guard.StartActivated(file); err != nil {
			t.Fatal(err)
		}
		if err := guard.Stop(); err != nil {
			t.Fatal(err)
		}
	}
}
