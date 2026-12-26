import ChecklistTransport
import Foundation
import WebKit

enum DesktopFailure: String, Error {
    case assets = "The shared page is missing or has changed."
    case timeout = "The shared page took too long to open."
    case handshake = "The shared page couldn’t start."
    case terminated = "The shared page stopped responding."
    case revoked = "Access to this project changed."
}

@MainActor
final class DesktopHost: NSObject, WKScriptMessageHandlerWithReply, WKNavigationDelegate {
    let view = UUID()
    let scheme: WebBundleSchemeHandler
    let stream: DesktopStream
    let project: DesktopProject
    weak var strip: StripSession?
    var proposal: (StripSelection) -> Void = { _ in }
    private var latest = 0
    private var placed = 0
    var selection: String
    /// What the page before this one told about its place, or nothing.
    var place = ""
    var keep: (String) -> Void = { _ in }
    var onFailure: (DesktopFailure) -> Void = { _ in }
    var sheet: (MediaSheet) -> Void = { _ in }
    var showNative: () -> Void = {}
    var select: (String, String?) -> Void = { _, _ in }
    var trace: (Wire) -> Void = { _ in }
    weak var page: WKWebView?
    private var lastNumber = 0
    private var pending: [Int: Task<Void, Never>] = [:]
    private var watchdog: Task<Void, Never>?
    private var clock: Task<Void, Never>?
    private var teardown: () -> Void = {}
    private var navigating = false
    private(set) var closed = false
    private(set) var ready = false
    private var decoding = false

    init(bundle: WebBundle, project: DesktopProject, selection: String = "",
         fetch: @escaping @Sendable (ProjectionQuery) async throws -> (Data, String?),
         load: @escaping DesktopFiles.Loader) {
        self.project = project
        self.selection = selection
        let reads = DesktopReads(project: project, view: view.uuidString, fetch: fetch)
        scheme = WebBundleSchemeHandler(bundle: bundle, files: DesktopFiles(reads: reads, load: load))
        stream = DesktopStream(project: project.id)
        super.init()
        stream.send = { [weak self] in self?.push($0) }
        stream.revoke = { [weak self] in self?.fail(.revoked) }
        scheme.failed = { [weak self] in self?.fail(.assets) }
    }

    func connect(_ events: DesktopEvents, client: ChecklistClient) {
        let key = events.add(stream, client: client)
        teardown = { events.remove(key) }
    }

    func start(pin: String, timeout: Duration = .seconds(15), content: WKUserContentController = .init()) -> WKWebView? {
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
        content.addUserScript(.init(source: DesktopAdapter.source(view: view),
                                    injectionTime: .atDocumentStart, forMainFrameOnly: true))
        let page = MediaBrowser(frame: .zero, configuration: config)
        self.page = page
        scheme.page = page
        page.navigationDelegate = self
        page.setAccessibilityLabel("Media review, read only")
        watchdog = Task { [weak self] in
            try? await Task.sleep(for: timeout)
            if !Task.isCancelled { self?.fail(.timeout) }
        }
        page.load(URLRequest(url: WebBundle.start))
        return page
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
        return Self.document(current) && trusted(message.frameInfo)
    }

    private func trusted(_ frame: WKFrameInfo) -> Bool {
        guard frame.isMainFrame, let url = frame.request.url, Self.document(url) else { return false }
        return matchesOrigin(frame.securityOrigin)
    }

    private func matchesOrigin(_ origin: WKSecurityOrigin) -> Bool {
        origin.protocol == WebBundle.scheme && origin.host == WebBundle.host && origin.port == 0
    }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage,
                               replyHandler: @escaping @MainActor @Sendable (Any?, String?) -> Void) {
        guard controller === page?.configuration.userContentController, authorized(message), let request = try? DesktopRequest(message.body, view: view.uuidString, after: lastNumber),
              pending.count < 32 else {
            replyHandler(nil, "Request refused")
            if !ready { fail(.handshake) }
            return
        }
        if request.operation == .proposal || request.operation == .deselect {
            latest = request.number
            strip?.willSelect(request.fields)
        }
        enqueue(request, reply: replyHandler)
    }

    private typealias Reply = @MainActor @Sendable (Any?, String?) -> Void

    private func enqueue(_ request: DesktopRequest, reply replyHandler: @escaping Reply) {
        lastNumber = request.number
        pending[request.number] = Task { [weak self] in
            guard let self, !self.closed, !Task.isCancelled else { replyHandler(nil, "Page closed"); return }
            defer { pending[request.number] = nil }
            do {
                var result = try await answer(request)
                guard !closed, !Task.isCancelled else { throw WatchIssue.denied }
                result["view"] = view.uuidString
                result["version"] = "1"
                result["number"] = String(request.number)
                trace(result)
                replyHandler(result, nil)
            } catch {
                clearStrip(for: request)
                replyHandler(nil, "Request refused")
                if !ready { fail(.handshake) }
            }
        }
    }

    /// A newer selection keeps its card.
    private func clearStrip(for request: DesktopRequest) {
        if latest == request.number { strip?.clear() }
    }

    private func answer(_ request: DesktopRequest) async throws -> Wire {
        if request.operation == .open, !scheme.adapterReady {
            scheme.adapterReady = true
            return project.capabilities(view: view.uuidString, selection: selection, place: place)
        }
        guard scheme.adapterReady else { throw WatchIssue.denied }
        return try await dispatch(request)
    }

    private func dispatch(_ request: DesktopRequest) async throws -> Wire {
        switch request.operation {
        case .read: return try await read(request.fields)
        case .native: showNative()
        case .deselect: clearStrip(for: request)
        case .subscribe, .unsubscribe: try follow(request)
        case .sheet, .inspect, .navigate, .proposal: try await present(request)
        case .select: try await changeSelection(request.text("item"))
        case .place: await keepPlace(request)
        case .failed: fail(.handshake)
        default: return try await binary(request)
        }
        return [:]
    }

    private func follow(_ request: DesktopRequest) throws {
        guard request.operation == .subscribe else { return stream.unsubscribe() }
        try stream.subscribe(after: request.text("after"))
        startClock()
    }

    private func present(_ request: DesktopRequest) async throws {
        let fields = request.fields
        let media = await scheme.files.reads.media
        guard !closed, !Task.isCancelled else { throw WatchIssue.denied }
        switch request.operation {
        case .sheet: sheet(try media.sheet(fields))
        case .inspect: sheet(try media.inspect(fields, project: project.id))
        default:
            let (round, item) = try media.selection(fields)
            if request.operation == .proposal {
                guard latest == request.number else { throw WatchIssue.denied }
                proposal(try StripSelection(fields, media: media, project: project.id))
            }
            selection = item ?? ""
            select(selection, round)
            if request.operation == .navigate { showNative() }
        }
    }

    private func read(_ fields: [String: String]) async throws -> Wire {
        guard let path = fields["path"] else { throw WatchIssue.denied }
        if path == "/v1/projects" { return try project.bootstrap(sequence: nil) }
        if path == "/v1/workspace/bootstrap" { return try project.bootstrap(sequence: stream.sequence) }
        do {
            return try await scheme.files.reads.read(path, validator: fields["validator"] ?? "")
        } catch ClientError.refused(404, let code) where code != "SCOPE_DENIED" {
            return ["status": 404, "body": BridgeReply.refusal(404, code: "NOT_FOUND").body ?? ""]
        } catch ClientError.refused(409, "CURSOR_RESET") {
            return ["status": 409, "body": BridgeReply.refusal(409, code: "CURSOR_RESET").body ?? ""]
        } catch {
            if WatchIssue(error) == .denied { fail(.revoked) }
            throw error
        }
    }

    private func changeSelection(_ key: String) async throws {
        guard key.hasPrefix("request:"), let pair = try JSONSerialization.jsonObject(with: Data(key.dropFirst(8).utf8)) as? [String],
              pair.count == 2, pair[0].opaqueID == project.id.opaqueID, pair[1].utf8.count <= 512 else { throw WatchIssue.denied }
        guard await scheme.files.reads.visible(pair[1]), !closed else { throw WatchIssue.denied }
        selection = pair[1]
        select(selection, nil)
    }

    private func startClock() {
        guard !ready else { return }
        ready = true
        watchdog?.cancel()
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
        if event["type"] as? String != "heartbeat" { strip?.change() }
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
        strip?.clear()
        watchdog?.cancel()
        clock?.cancel()
        pending.values.forEach { $0.cancel() }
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
    /// A note can only name the round that this page shows. Anything else is ignored, and the last good note stays.
    private func keepPlace(_ request: DesktopRequest) async {
        let note = request.text("place"), shown = await scheme.files.reads.media.header["id"].string.opaqueID
        let named = (try? JSONDecoder().decode(WatchValue.self, from: Data(note.utf8)))?["round"].string.opaqueID
        guard !closed, request.number > placed, let shown, named == shown else { return }
        placed = request.number
        keep(note)
    }

    private func binary(_ request: DesktopRequest) async throws -> Wire {
        let files = scheme.files, handle = request.fields["handle"] ?? ""
        switch request.operation {
        case .openOriginal:
            guard let path = request.fields["path"], path.hasPrefix("/v1/web/"),
                  let url = URL(string: "checklist-app://localhost" + path, encodingInvalidCharacters: false) else { throw WatchIssue.denied }
            let id = try await files.open(url)
            return ["handle": id, "bytes": try files.asset(id).bytes.count]
        case .release: files.release(handle); return [:]
        case .range:
            let asset = try await files.checkedAsset(handle)
            let offset = try request.integer("offset", through: asset.bytes.count)
            let count = try request.integer("length", through: VerifiedAsset.rangeLimit)
            guard count > 0, count <= asset.bytes.count - offset else { throw WatchIssue.denied }
            return ["bytes": asset.bytes[offset..<(offset + count)].base64EncodedString()]
        case .frame:
            guard !decoding else { throw WatchIssue.denied }
            decoding = true
            defer { decoding = false }
            let asset = try await files.checkedAsset(handle)
            let frame = try await DesktopFrame.decode(asset, at: request.integer("timeUs", through: DesktopFrame.maxTime))
            guard try await files.checkedAsset(handle) === asset else { throw WatchIssue.denied }
            return frame
        default: throw WatchIssue.denied
        }
    }
}
