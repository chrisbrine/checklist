import WebKit

/// WebKit may not open a separate surface over the host buttons.
final class MediaBrowser: WKWebView {
    static let isolation = """
        for (const name of ["dragstart", "contextmenu"]) {
          window.addEventListener(name, event => event.preventDefault(), true);
        }
        window.addEventListener("pointerover", event => {
          for (const node of event.composedPath()) node.removeAttribute?.("title");
        }, true);
        """

    override func menu(for event: NSEvent) -> NSMenu? { nil }
    override func willOpenMenu(_ menu: NSMenu, with event: NSEvent) { menu.cancelTracking() }
    override func addToolTip(_ rect: NSRect, owner: Any, userData data: UnsafeMutableRawPointer?) -> NSView.ToolTipTag { 0 }
}

/// The reviewed host.js module exports useHost. Install the portable adapter before
/// releasing main.js. Only this outer binding knows about the WebKit message port.
enum DesktopAdapter {
    static let adapter = """
        (async (port, view) => {
          let number = 0, stream = null, generation = 0;
          async function request(operation, fields = {}) {
            const id = String(++number);
            const reply = await port({operation, version: "1", view, number: id, ...fields});
            if (reply.view !== view || reply.number !== id || reply.version !== "1") throw Error("Page changed");
            return reply;
          }
          function event(frame) {
            if (frame.view !== view || !stream) return;
            const cursor = "view_" + frame.sequence;
            // The reviewed Wasm SSE decoder accepts only gateway projection fields.
            // Preserve the full reconciled identity for desktop record subscribers.
            if (frame.type === "change") window.dispatchEvent(new CustomEvent("checklistChange", {detail: Object.freeze(frame)}));
            const change = {project_id: frame.project, projection: "needs_you", projections: ["needs_you", "media"]};
            const payload = frame.type === "change" ? "data: " + JSON.stringify(change) + "\\n" : "";
            const text = "event: " + frame.type + "\\nid: " + cursor + "\\n" + payload + "\\n";
            stream.enqueue(new TextEncoder().encode(text));
          }
          async function events({headers, signal}) {
            const epoch = ++generation;
            const stop = () => {
              if (generation !== epoch || !stream) return;
              const previous = stream;
              stream = null;
              try { previous.close(); } catch { /* Already cancelled by the reader. */ }
              void request("unsubscribe");
            };
            const body = new ReadableStream({start(c) { stream = c; }, cancel: stop});
            signal?.addEventListener("abort", stop, {once: true});
            await request("subscribe", {after: headers["Last-Event-ID"] ?? "view_0"});
            return new Response(body, {headers: {"Content-Type": "text/event-stream"}});
          }
          try {
            const {useHost} = await import("checklist-app://localhost/host.js");
            const host = useHost({
              kind: "desktop",
              openSession: async () => null,
              async fetch(path, options = {}) {
                options.signal?.throwIfAborted();
                if ((options.method ?? "GET") !== "GET" || options.body != null) throw Error("Read only");
                if (path === "/v1/events") return events(options);
                const validator = new Headers(options.headers).get("If-None-Match") ?? "";
                const result = await request("read", {path, validator});
                options.signal?.throwIfAborted();
                const headers = {"Content-Type": "application/json"};
                if (result.etag) headers.ETag = result.etag;
                return new Response(result.body ?? null, {status: result.status, headers});
              }
            });
            const capabilities = await request("open");
            if (capabilities.chrome !== "host" || capabilities.actions.length) throw Error("Wrong host");
            host.capabilities = Object.freeze(capabilities);
            host.request = request;
            Object.freeze(host);
            \(PortablePort.source)
            const nav = new URLSearchParams({project: capabilities.project, tab: "media"});
            history.replaceState(null, "", "#" + nav);
            Object.defineProperty(globalThis, "checklistDesktop", {value: Object.freeze({event, request, capabilities})});
            const find = id => document.getElementById(id);
            const configure = () => {
              document.querySelector(".topbar").style.display = "none";
              find("rail").style.display = "none";
              find("tabs").style.display = "none";
              find("shell").style.gridTemplateColumns = "minmax(0,1fr)";
              find("main").style.gridColumn = "1";
              find("main").setAttribute("aria-label", "Media review");
              find("detail").style.display = "none";
              new MutationObserver(() => {
                const detail = find("shell").dataset.view === "detail";
                find("detail").style.display = detail ? "block" : "none";
                find("main").style.display = detail ? "none" : "block";
              }).observe(find("shell"), {attributes: true, attributeFilter: ["data-view"]});
              find("list").addEventListener("click", e => {
                const button = e.target.closest(".take-head button");
                if (button) void request("select", {item: button.dataset.key});
              });
              // TakeDeck reads the initial preference and remembers explicit playback
              // choices across scrolling. Change its state only when the OS setting changes.
              window.matchMedia("(prefers-reduced-motion: reduce)").addEventListener("change", event => {
                const toggle = document.querySelector('[data-key="takes:pause"]');
                if (!event.matches) return;
                if (toggle?.textContent === "Pause all takes") toggle.click();
                for (const card of document.querySelectorAll('.take-toggle[data-sign="pause"]:not([hidden])')) card.click();
              });
              const offerNative = link => {
                const button = document.createElement("button");
                button.type = "button";
                button.textContent = "Open in Native";
                button.onclick = async () => {
                  const item = button.closest(".take-card")?.querySelector(".take-head button")?.dataset.key;
                  try {
                    if (item) {
                      await request("select", {item});
                      await request("native");
                    } else {
                      const parts = new URL(link.href).pathname.split("/");
                      if (parts.length !== 10 || parts[5] !== "media") throw Error("Not a take");
                      const [round, id, target, reference] = parts.slice(6).map(decodeURIComponent);
                      await request("inspect", {round, item: id, target, reference});
                    }
                  } catch {
                    button.textContent = "This take changed. Refresh to try again.";
                  }
                };
                link.replaceWith(button);
              };
              // The reviewed browser package uses a new browsing context for downloads.
              // Keep the host closed to popups and offer the same take on the native desk.
              new MutationObserver(changes => {
                for (const change of changes) for (const node of change.addedNodes) {
                  if (node.nodeType !== Node.ELEMENT_NODE) continue;
                  if (node.matches("a.download")) offerNative(node);
                  node.querySelectorAll("a.download").forEach(offerNative);
                  for (const note of node.querySelectorAll(".take-fault p, .hint")) {
                    if (note.textContent.startsWith("This browser does not show files of this format.") ||
                        note.textContent.startsWith("Download only.")) {
                      note.textContent = "Switch to Native to open this format.";
                    }
                  }
                }
              }).observe(find("shell"), {childList: true, subtree: true});
              let restored = false;
              new MutationObserver(() => {
                const hint = find("list").querySelector(".hint");
                if (hint?.textContent.startsWith("To decide, open Media review")) {
                  hint.textContent = "Read only. Switch to Native to make decisions.";
                }
                if (!restored && capabilities.selection) {
                  const key = "request:" + JSON.stringify([capabilities.project, capabilities.selection]);
                  const selected = Array.from(find("list").querySelectorAll(".take-head button")).find(b => b.dataset.key === key);
                  if (selected) {
                    restored = true;
                    selected.setAttribute("aria-current", "true");
                    selected.scrollIntoView({block:"nearest"});
                  }
                }
              }).observe(find("list"), {childList:true});
            };
            if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", configure, {once:true});
            else configure();
          } catch { void request("failed"); }
        })(message => window.webkit.messageHandlers.desktop.postMessage(message), "__VIEW__");
        """

    static func source(view: UUID) -> String {
        adapter.replacingOccurrences(of: "__VIEW__", with: view.uuidString)
    }
}
