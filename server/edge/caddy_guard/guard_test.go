package transferguard

import (
	"io"
	"net"
	"os"
	"path/filepath"
	"syscall"
	"testing"
	"time"
)

func TestTransfersConnectedDescriptorWithoutReading(t *testing.T) {
	// The native fixture stays under the supplied build directory. A run may
	// retain its abandoned socket entry as evidence.
	dir := os.Getenv("CHECKLIST_CADDY_GUARD_TEST_DIR")
	if dir == "" {
		t.Skip("set CHECKLIST_CADDY_GUARD_TEST_DIR to a private build directory")
	}
	owned, err := os.MkdirTemp(dir, "fd-")
	if err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(owned, "s")
	receiver, err := net.ListenUnix("unix", &net.UnixAddr{Name: path, Net: "unix"})
	if err != nil {
		t.Fatal(err)
	}
	receiver.SetUnlinkOnClose(false)
	defer receiver.Close()
	deadline := time.Now().Add(3 * time.Second)
	if err := receiver.SetDeadline(deadline); err != nil {
		t.Fatal(err)
	}

	proxy := Guard{Listen: "127.0.0.1:0", EdgeSocket: path}
	// Production refuses a zero port. Use an available ephemeral test port.
	bound, err := net.Listen("tcp", proxy.Listen)
	if err != nil {
		t.Fatal(err)
	}
	proxy.Listen = bound.Addr().String()
	if err := bound.Close(); err != nil {
		t.Fatal(err)
	}
	if err := proxy.Start(); err != nil {
		t.Fatal(err)
	}
	defer proxy.Stop()
	// Caddy starts a replacement before it stops the current app.
	replacement := Guard{Listen: proxy.Listen, EdgeSocket: path}
	if err := replacement.Start(); err != nil {
		t.Fatalf("same-address configuration reload: %v", err)
	}
	if err := replacement.Stop(); err != nil {
		t.Fatal(err)
	}

	client, err := net.DialTimeout("tcp", proxy.Listen, time.Second)
	if err != nil {
		t.Fatal(err)
	}
	defer client.Close()
	if err := client.SetDeadline(deadline); err != nil {
		t.Fatal(err)
	}
	if _, err := io.WriteString(client, "hello"); err != nil {
		t.Fatal(err)
	}

	control, err := receiver.AcceptUnix()
	if err != nil {
		t.Fatal(err)
	}
	defer control.Close()
	if err := control.SetReadDeadline(deadline); err != nil {
		t.Fatal(err)
	}
	b := make([]byte, 1)
	oob := make([]byte, syscall.CmsgSpace(4))
	n, oobn, _, _, err := control.ReadMsgUnix(b, oob)
	if err != nil || n != 1 || b[0] != 1 {
		t.Fatalf("control marker or read failed: %v", err)
	}
	messages, err := syscall.ParseSocketControlMessage(oob[:oobn])
	if err != nil || len(messages) != 1 {
		t.Fatalf("expected one descriptor message: %v", err)
	}
	files, err := syscall.ParseUnixRights(&messages[0])
	if err != nil || len(files) != 1 {
		t.Fatalf("expected one descriptor: %v", err)
	}
	fd := os.NewFile(uintptr(files[0]), "accepted descriptor")
	conn, err := net.FileConn(fd)
	fd.Close()
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	if err := conn.SetDeadline(deadline); err != nil {
		t.Fatal(err)
	}
	got := make([]byte, 5)
	if _, err := io.ReadFull(conn, got); err != nil || string(got) != "hello" {
		t.Fatalf("listener consumed data before handoff: %v", err)
	}
	if _, err := io.WriteString(conn, "ack"); err != nil {
		t.Fatal(err)
	}
	ack := make([]byte, 3)
	if _, err := io.ReadFull(client, ack); err != nil || string(ack) != "ack" {
		t.Fatalf("descriptor could not reply directly: %v", err)
	}
}

func TestRejectsWildcardAndRelativeControl(t *testing.T) {
	for _, guard := range []Guard{
		{Listen: "0.0.0.0:23902", EdgeSocket: "/unused"},
		{Listen: "[::]:23902", EdgeSocket: "/unused"},
		{Listen: "127.0.0.1:23902", EdgeSocket: "relative"},
	} {
		if guard.Start() == nil {
			guard.Stop()
			t.Fatal("unsafe listener configuration accepted")
		}
	}
}
