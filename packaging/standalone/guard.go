// The standalone binary links only Caddy core and the descriptor handoff app.
// It has no HTTP handlers, admin endpoint, automatic certificates or fallback.
package main

import (
	"encoding/json"
	"fmt"
	"os"
	"os/signal"
	"syscall"

	_ "checklist.local/caddy/transferguard"
	"github.com/caddyserver/caddy/v2"
)

func main() {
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
	stop := make(chan os.Signal, 1)
	signal.Notify(stop, syscall.SIGINT, syscall.SIGTERM)
	<-stop
	if caddy.Stop() != nil {
		os.Exit(1)
	}
}
