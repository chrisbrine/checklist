import WebKit

/// One mouse or key event that the app itself saw for its web view. It serves one request of the page.
@MainActor
struct PagePress {
    var genuine: @MainActor (NSEvent) -> Bool = PagePress.fromDevice
    private var time: TimeInterval?

    mutating func began(_ event: NSEvent) {
        let repeated = event.type == .keyDown && event.isARepeat
        time = !repeated && genuine(event) ? event.timestamp : nil
    }

    /// The page hears a click when the button goes up. A long hold still belongs to the event that began it.
    mutating func ended(_ event: NSEvent) { time = time != nil && genuine(event) ? event.timestamp : nil }

    mutating func take(at now: TimeInterval = ProcessInfo.processInfo.systemUptime) -> Bool {
        defer { time = nil }
        guard let time else { return false }
        return now >= time && now <= time + 0.5
    }

    /// The same test as on the strip: from a device, and the event that the app handles now.
    private static func fromDevice(_ event: NSEvent) -> Bool {
        guard NSApplication.shared.currentEvent === event, let origin = event.cgEvent else { return false }
        return origin.getIntegerValueField(.eventSourceUnixProcessID) == 0 &&
            origin.getIntegerValueField(.eventSourceStateID) == Int64(CGEventSourceStateID.hidSystemState.rawValue)
    }
}

/// WebKit may not open a separate surface over the host buttons.
final class MediaBrowser: WKWebView {
    var press = PagePress()
    /// The owner did something in the page that can change what it shows.
    var stirred: () -> Void = {}

    override func mouseDown(with event: NSEvent) { press.began(event); stirred(); super.mouseDown(with: event) }
    override func mouseUp(with event: NSEvent) { press.ended(event); stirred(); super.mouseUp(with: event) }
    override func keyDown(with event: NSEvent) { press.began(event); stirred(); super.keyDown(with: event) }
    override func keyUp(with event: NSEvent) { press.ended(event); super.keyUp(with: event) }
    /// The end of a swipe comes as an event without a distance.
    override func scrollWheel(with event: NSEvent) {
        if event.scrollingDeltaX != 0 || event.scrollingDeltaY != 0 { stirred() }
        super.scrollWheel(with: event)
    }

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
    /// Only an actual ticket can name a row. Other records, wildcards and IDs that cannot
    /// be sent in the comma-separated list require a refresh of the whole projection.
    static let change = #"""
        function change(frame) {
          const {project, classes, kind, id} = frame;
          const body = {project_id: project, projection: classes[0]};
          if (classes.length > 1) body.projections = classes;
          if ((kind === "task" || kind === "ticket") && classes.includes("tickets") &&
              typeof id === "string" && id && id !== "*" && !/[,\p{Cc}]/u.test(id) &&
              new TextEncoder().encode(id).length <= 512) body.tickets = [{id}];
          return body;
        }
        """#

    static let adapter = """
        (async (port, view) => {
          let number = 0, stream = null, generation = 0;
          \(change)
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
            const payload = frame.type === "change" ? "data: " + JSON.stringify(change(frame)) + "\\n" : "";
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
                const headers = {"Content-Type": result.type ?? "application/json"};
                if (result.etag) headers.ETag = result.etag;
                return new Response(result.body ?? null, {status: result.status, headers});
              }
            });
            const capabilities = await request("open");
            if (capabilities.chrome !== "host" || capabilities.actions.length) throw Error("Wrong host");
            host.capabilities = Object.freeze(capabilities);
            host.request = request;
            Object.freeze(host);
            if (capabilities.start?.surface === "overview") {
              // Load only the pinned decoder. The ordinary entry awaits the same result and reports any failure.
              void import("checklist-app://localhost/read.js").then(module => module.loadWebCore()).catch(() => {});
            }
            __SCRIPT__
            const nav = new URLSearchParams(Object.entries(capabilities.start).sort());
            history.replaceState(null, "", "#" + nav);
            Object.defineProperty(globalThis, "checklistDesktop", {value: Object.freeze({event, request, capabilities})});
          } catch { void request("failed"); }
        })(message => window.webkit.messageHandlers.desktop.postMessage(message), "__VIEW__");
        """

    /// For a page of another module. The rules of the surface are checked natively, so this only shapes a request.
    static let port = """
        const portRequest = async (kind, args = {}) => {
          if (kind !== "place" && !capabilities.requests.includes(kind)) throw Error("Unknown request");
          const fields = {};
          for (const [name, value] of Object.entries(args)) {
            if (value !== null && typeof value !== "string") throw Error("Invalid field");
            fields[name] = value ?? "";
          }
          return request(kind, fields);
        };
        Object.defineProperty(window, "__checklistHost", {value: Object.freeze({
          version: 1, modifier: "⌘", place: capabilities.place, request: portRequest,
          capabilities: Object.freeze([...new Set(["chrome", "place", ...capabilities.capabilities])])
        })});
        """

    static func source(view: UUID, script: String?) -> String {
        adapter.replacingOccurrences(of: "__SCRIPT__", with: script ?? port).replacingOccurrences(of: "__VIEW__", with: view.uuidString)
    }
}
