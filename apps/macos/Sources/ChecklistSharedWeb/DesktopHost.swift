import ChecklistTransport
import Foundation
import WebKit

/// One view of one signed page. It checks who asks, what and for which project. Only then it asks the surface.
@MainActor
final class DesktopHost: NSObject, WKScriptMessageHandlerWithReply, WKNavigationDelegate {
    private struct Work {
        let task: Task<Void, Never>
        let scoped: Bool
    }
    typealias Maker = @MainActor (any PageReader) -> any PageSurface

    let view = UUID()
    let scheme: WebBundleSchemeHandler
    let stream: DesktopStream
    let surface: any PageSurface
    let scope: PageScope
    private let rules: PageRules
    private var home: (any HomeSurface)? { surface as? any HomeSurface }
    private var placed = 0
    /// What the page before this one told about its place, or nothing.
    var place = ""
    var keep: (String) -> Void = { _ in }
    var onFailure: (DesktopFailure) -> Void = { _ in }
    /// The page stands on the screen. A page that lost its place among the changes reads again and says so again.
    var onOpen: () -> Void = {}
    var trace: (Wire) -> Void = { _ in }
    weak var page: MediaBrowser?
    private var lastNumber = 0
    private var pending: [Int: Work] = [:]
    var offer: (number: Int, reply: Reply)?
    private var watchdog: Task<Void, Never>?
    private var deadline: Duration?
    var windowVisible = true {
        didSet { if oldValue != windowVisible { expect(within: deadline) } }
    }
    private var clock: Task<Void, Never>?
    private var teardown: () -> Void = {}
    private var navigating = false
    private(set) var closed = false
    private(set) var ready = false
    var decoding = false

    init(bundle: WebBundle, source: PageSource, make: Maker) {
        let reader = DesktopReader(), surface = make(reader)
        let scope = PageScope(surface.projects), rules = PageRules(surface)
        (self.surface, self.scope, self.rules) = (surface, scope, rules)
        let reads = DesktopReads(surface: surface, rules: rules, scope: scope, view: view.uuidString, source: source)
        let files = DesktopFiles(reads: reads, load: source.load)
        reader.files = files
        scheme = WebBundleSchemeHandler(bundle: bundle, files: files)
        stream = DesktopStream(scope: scope) { [weak surface] in surface?.classes(of: $0) ?? [] }
        super.init()
        stream.send = { [weak self] in self?.push($0) }
        stream.revoke = { [weak self] in self?.end($0) }
        scheme.failed = { [weak self] in self?.fail(.assets) }
    }

    func connect(_ events: DesktopEvents, client: ChecklistClient) {
        let key = events.add(stream, client: client)
        teardown = { events.remove(key) }
    }

    func start(pin: String, timeout: Duration = .seconds(15), content: WKUserContentController = .init()) -> WKWebView? {
        guard !scope.projects.isEmpty || (surface.installationOnly && surface.projects.isEmpty && surface.routes.isEmpty)
        else { fail(.scope); return nil }
        guard scheme.bundle.verified(against: pin) else { fail(.assets); return nil }
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        config.preferences.javaScriptCanOpenWindowsAutomatically = false
        config.preferences.isElementFullscreenEnabled = false
        config.mediaTypesRequiringUserActionForPlayback = [.audio]
        config.setURLSchemeHandler(scheme, forURLScheme: WebBundle.scheme)
        config.userContentController = content
        content.addScriptMessageHandler(self, contentWorld: .page, name: "desktop")
        content.addUserScript(.init(source: MediaBrowser.isolation, injectionTime: .atDocumentStart,
                                    forMainFrameOnly: true, in: .defaultClient))
        content.addUserScript(.init(source: DesktopAdapter.source(view: view, script: home?.script),
                                    injectionTime: .atDocumentStart, forMainFrameOnly: true))
        let page = MediaBrowser(frame: .zero, configuration: config)
        self.page = page
        scheme.page = page
        home?.opened(page)
        page.navigationDelegate = self
        page.setAccessibilityLabel(surface.title)
        expect(within: timeout)
        page.load(URLRequest(url: WebBundle.start))
        return page
    }

    /// Hidden WebKit pages may defer subscribing. Give the page a full opening interval when it returns.
    func expect(within timeout: Duration?) {
        watchdog?.cancel()
        deadline = timeout
        guard let timeout, windowVisible else { return }
        watchdog = Task { [weak self] in
            try? await Task.sleep(for: timeout, clock: .suspending)
            if !Task.isCancelled { self?.fail(.timeout) }
        }
    }

    nonisolated static func document(_ url: URL) -> Bool {
        url.absoluteString.split(separator: "#", maxSplits: 1).first == Substring(WebBundle.start.absoluteString)
    }

    func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction,
                 decisionHandler: @escaping @MainActor (WKNavigationActionPolicy) -> Void) {
        guard !closed, webView === page, !navigating, action.targetFrame?.isMainFrame == true,
              action.request.url == WebBundle.start, action.navigationType == .other, !action.shouldPerformDownload else {
            decisionHandler(.cancel)
            return
        }
        navigating = true
        decisionHandler(.allow)
    }

    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
        if webView === page { fail(.terminated) }
    }

    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) { fail(.handshake) }
    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) { fail(.handshake) }

    private func authorized(_ message: WKScriptMessage) -> Bool {
        guard !closed, let page, message.webView === page, let current = page.url else { return false }
        return Self.document(current) && message.frameInfo.isShared
    }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage,
                               replyHandler: @escaping @MainActor @Sendable (Any?, String?) -> Void) {
        do {
            guard controller === page?.configuration.userContentController, authorized(message) else { throw WatchIssue.denied }
            try receive(message.body, reply: replyHandler)
        } catch { refuse(replyHandler) }
    }

    private func refuse(_ reply: Reply) {
        reply(nil, "Request refused")
        if !ready { fail(.handshake) }
    }

    /// Here the message is still arriving. Text that the owner types goes over now, before any other work.
    func receive(_ body: Any, reply: @escaping Reply) throws {
        let request = try DesktopRequest(body, view: view.uuidString, after: lastNumber, rules: rules.requests)
        guard !closed, pending.count < 32 || request.rule?.immediate == true else { throw WatchIssue.denied }
        lastNumber = request.number
        var action: PageRequest?
        if let rule = request.rule {
            guard scheme.adapterReady else { throw WatchIssue.denied }
            let asked = PageRequest(kind: request.kind, fields: request.fields, view: view, number: request.number)
            guard scope.allows(asked) else { throw WatchIssue.denied }
            if rule.press, page?.press.take() != true {
                return try confirm(request, asking: asked, reply: reply)
            }
            if let result = try surface.received(asked) { return finish(request, result, reply: reply) }
            guard !rule.immediate else { throw WatchIssue.denied }
            action = asked
        }
        enqueue(request, action: action, reply: reply)
    }

    private func enqueue(_ request: DesktopRequest, action: PageRequest?, reply: @escaping Reply) {
        let task = Task { [weak self] in
            guard let self, !self.closed, !Task.isCancelled else { reply(nil, "Page closed"); return }
            defer { pending[request.number] = nil }
            do {
                let result = try await result(of: request, action)
                guard !closed, !Task.isCancelled else { throw WatchIssue.denied }
                finish(request, result, reply: reply)
            } catch where request.operation == .read { reply(nil, "Request refused") } catch { refuse(reply) }
        }
        pending[request.number] = Work(task: task, scoped: request.operation?.isScoped == true)
    }

    private func result(of request: DesktopRequest, _ action: PageRequest?) async throws -> Wire {
        if let action { return try await perform(action) }
        if request.operation == .open, !scheme.adapterReady {
            scheme.adapterReady = true
            await surface.prepare()
            var opening = rules.opening(view: view.uuidString, place: place, capabilities: surface.capabilities)
            if let home { opening["selection"] = home.selection }
            return opening
        }
        guard scheme.adapterReady else { throw WatchIssue.denied }
        switch request.operation {
        case .read: return try await read(request.fields)
        case .subscribe, .unsubscribe, .forgot: try follow(request)
        case .place: keepPlace(request)
        case .failed: fail(.handshake)
        default: return try await binary(request)
        }
        return [:]
    }

    private func follow(_ request: DesktopRequest) throws {
        if request.operation == .forgot { return try stream.forget(before: request.text("after")) }
        guard request.operation == .subscribe else { return stream.unsubscribe() }
        let isCurrent = try stream.subscribe(after: request.text("after"))
        startClock()
        guard isCurrent || page?.alphaValue == 1, !stream.owesForgetting else { return }
        expect(within: nil)
        page?.alphaValue = 1
        onOpen()
    }

    private func read(_ fields: [String: String]) async throws -> Wire {
        guard let path = fields["path"] else { throw WatchIssue.denied }
        if path == "/v1/projects" { return try scope.bootstrap(sequence: nil) }
        if path == "/v1/workspace/bootstrap" { return try scope.bootstrap(sequence: stream.sequence) }
        do {
            return try await scheme.files.reads.read(path, validator: fields["validator"] ?? "")
        } catch {
            if let (status, code) = refusal(error) { return ["status": status, "body": #"{"error":{"code":"\#(code)"}}"#] }
            if let ended = error as? ProjectEnded { end(ended.project) }
            // Only the service can end access. Any other failure costs the page this one read, also while it starts.
            else if error is ClientError, WatchIssue(error) == .denied { fail(.revoked) }
            throw error
        }
    }

    /// The answers that the rules of the page know. The words of the service stay here.
    private func refusal(_ error: any Error) -> (Int, String)? {
        switch error {
        case ClientError.refused(404, let code) where code != "SCOPE_DENIED": (404, "NOT_FOUND")
        case ClientError.refused(409, "CURSOR_RESET"): (409, "CURSOR_RESET")
        // An older server refuses a new name in a query. The page then asks without it.
        case ClientError.refused(400, _) where home == nil: (400, "INVALID_INPUT")
        // The service is busy or away, and this read can work later.
        case let error as ClientError where WatchIssue(error) == .stale: (503, "UNAVAILABLE")
        default: nil
        }
    }

    private func startClock() {
        guard !ready else { return }
        ready = true
        clock = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(DesktopStream.interval))
                guard let self, !Task.isCancelled else { return }
                scheme.files.expire()
                stream.heartbeat()
            }
        }
    }

    private func push(_ event: Wire) {
        guard !closed, let page else { return }
        if event["type"] as? String != "heartbeat" { surface.changed() }
        var frame = event
        frame["view"] = view.uuidString
        trace(frame)
        page.callAsyncJavaScript("globalThis.checklistDesktop.event(frame)", arguments: ["frame": frame],
                                 in: nil, in: .page) { [weak self] result in
            if case .failure = result { self?.fail(.terminated) }
        }
    }

    func fail(_ reason: DesktopFailure) {
        guard !closed else { return }
        close()
        onFailure(reason)
    }

    func close() {
        guard !closed else { return }
        closed = true
        cancelOffer()
        scope.close()
        surface.end()
        expect(within: nil)
        clock?.cancel()
        pending.values.forEach { $0.task.cancel() }
        stream.unsubscribe()
        scheme.close()
        teardown()
        page?.isHidden = true
        page?.configuration.userContentController.removeScriptMessageHandler(forName: "desktop", contentWorld: .page)
        page?.navigationDelegate = nil
        page?.stopLoading()
        page = nil
    }
}

extension DesktopHost {
    /// The window shows other projects now. One that ended here cannot come back with an older list.
    func follow(_ projects: [PageProject]) {
        if surface.installationOnly {
            if !projects.isEmpty { fail(.projects) }
            return
        }
        let before = scope.ids
        guard !closed, scope.replace(with: projects) else { return }
        cancelOffer()
        guard !scope.overflows(projects) else { return fail(.scope) }
        guard scope.ids == before, let first = scope.projects.first else { return adopt(lost: !before.isSubset(of: scope.ids)) }
        // Only names changed. The page reads them again and keeps everything else.
        surface.scope(to: scope.projects)
        stream.publish("project", id: "*", in: first.id, ["projects"])
    }

    /// Access to one project ended, or to all of them.
    func end(_ project: String?) {
        guard !closed else { return }
        guard let project else { return fail(.revoked) }
        if scope.end(project) { adopt(lost: true) }
    }

    /// What this view holds of a lost project goes now: files, cursors, running reads and the picture of the page.
    /// The page is shown when it follows the changes of the others and has said that it forgot this one. Its reads can
    /// still fail or take long then, so following alone says nothing about its rows.
    private func adopt(lost: Bool) {
        cancelOffer()
        guard !scope.projects.isEmpty else { return fail(.revoked) }
        surface.scope(to: scope.projects)
        if lost {
            page?.alphaValue = 0
            scheme.files.invalidate()
            pending.values.forEach { if $0.scoped { $0.task.cancel() } }
            place = ""
            keep("")
            if ready { expect(within: .seconds(15)) }
        }
        stream.restart(lost: lost)
    }

    /// A project can leave the window while the surface still works for it. Then the page hears nothing more about it.
    private func perform(_ action: PageRequest) async throws -> Wire {
        let reply = try await surface.perform(action)
        guard scope.allows(action) else { throw WatchIssue.stale }
        return reply
    }

    private func keepPlace(_ request: DesktopRequest) {
        let note = request.text("place")
        guard request.number > placed, let value = try? JSONDecoder().decode(WatchValue.self, from: Data(note.utf8)),
              let kept = surface.kept(of: PageValue(value)) else { return }
        placed = request.number
        keep(kept)
    }
}
