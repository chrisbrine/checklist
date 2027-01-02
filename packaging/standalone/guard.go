// The standalone binary links only Caddy core and the descriptor handoff app.
// It has no HTTP handlers, admin endpoint, automatic certificates or fallback.
package main

import (
	"encoding/json"
	"fmt"
	"os"
	"os/signal"
	"strconv"
	"syscall"

	transferguard "checklist.local/caddy/transferguard"
	"github.com/caddyserver/caddy/v2"
)

func main() {
	stop := make(chan os.Signal, 1)
	signal.Notify(stop, syscall.SIGINT, syscall.SIGTERM)
	if len(os.Args) == 2 && os.Args[1] == "--activated" {
		activated(stop)
		return
	}
	if len(os.Args) != 3 {
		fmt.Fprintln(os.Stderr, "usage: checklist-guard IP:PORT SOCKET")
		os.Exit(2)
	}
	app := map[string]string{"listen": os.Args[1], "edge_socket": os.Args[2]}
	config, err := json.Marshal(map[string]any{
		"admin": map[string]bool{"disabled": true},
		"apps":  map[string]any{"checklist_transfer_guard": app},
	})
	if err != nil || caddy.Load(config, true) != nil {
		fmt.Fprintln(os.Stderr, "transfer guard startup failed")
		os.Exit(1)
	}
	<-stop
	if caddy.Stop() != nil {
		os.Exit(1)
	}
}

func activated(stop <-chan os.Signal) {
	if os.Getenv("LISTEN_FDS") != "1" || os.Getenv("LISTEN_PID") != strconv.Itoa(os.Getpid()) {
		fmt.Fprintln(os.Stderr, "expected exactly one manager socket")
		os.Exit(1)
	}
	g := transferguard.Guard{Listen: "127.0.0.1:18444", EdgeSocket: "/run/checklist-guard/socket"}
	file := os.NewFile(3, "transfer")
	if err := g.StartActivated(file); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	file.Close()
	<-stop
	if g.Stop() != nil {
		os.Exit(1)
	}
}
