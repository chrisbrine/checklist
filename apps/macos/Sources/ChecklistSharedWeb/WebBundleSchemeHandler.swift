import ChecklistTransport
import Foundation
import WebKit

/// The compiled shared frontend at `checklist-app://localhost/`: a closed file allowlist, fixed MIME types and a
/// strict Content-Security-Policy. Nothing outside the staged WebApp directory is reachable.
public struct WebBundle: Sendable {
    public static let scheme = "checklist-app"
    public static let host = "localhost"
    public static let start = URL(string: "checklist-app://localhost/")!
    static let byteLimit = 32 * 1024 * 1024

    private let assets: [String: WebAsset]

    public static let contentSecurityPolicy = [
        "default-src 'self' checklist-app:", "script-src 'self' 'wasm-unsafe-eval' checklist-app:",
        "style-src 'self' checklist-app:", "connect-src 'self' checklist-app:", "img-src 'self' checklist-app:",
        "media-src 'self' checklist-app:", "font-src 'none'", "object-src 'none'", "base-uri 'none'",
        "form-action 'none'", "frame-src 'none'", "frame-ancestors 'none'", "worker-src 'none'",
    ].joined(separator: "; ")

    public struct Reply: Sendable, Equatable {
        public let status: Int
        public let headers: [String: String]
        public let body: Data
    }

    public let root: URL

    public init(root: URL) {
        self.root = root.standardizedFileURL
        assets = WebAsset.inventory(at: self.root) ?? [:]
    }

    func verified(against pin: String) -> Bool {
        guard !assets.isEmpty, let raw = WebAsset.read("asset-manifest.json", at: root, limit: 256 * 1024),
              raw.sha256 == pin, let names = try? FileManager.default.contentsOfDirectory(atPath: root.path),
              Set(names) == Set(assets.keys).union(["asset-manifest.json"]) else { return false }
        return assets.allSatisfy { $0.value.verifiedData($0.key, at: root) != nil }
    }

    private static func assetName(for url: URL) -> String? {
        guard isBundleOrigin(url), url.query == nil, url.fragment == nil else { return nil }
        let path = url.path(percentEncoded: true)
        if path == "/" || path.isEmpty { return "index.html" }
        let name = String(path.dropFirst())
        guard path.first == "/", !name.contains("/"), !name.contains("%") else { return nil }
        return name
    }

    private static func isBundleOrigin(_ url: URL) -> Bool {
        url.scheme == scheme && url.host == host && url.port == nil && url.user == nil && url.password == nil
    }

    /// The full response for one request, read from a regular, non-symlink file inside `root`.
    public func reply(for url: URL) -> Reply {
        guard let name = Self.assetName(for: url), let asset = assets[name],
              let body = asset.verifiedData(name, at: root) else { return refusal(404) }
        return Reply(status: 200, headers: headers(asset.mediaType), body: body)
    }

    private func refusal(_ status: Int) -> Reply {
        Reply(status: status, headers: headers("text/plain; charset=utf-8"), body: Data())
    }

    private func headers(_ mime: String) -> [String: String] {
        [
            "Content-Type": mime,
            "Content-Security-Policy": Self.contentSecurityPolicy,
            "Cache-Control": "no-store",
            "X-Content-Type-Options": "nosniff",
            "Referrer-Policy": "no-referrer",
            "Cross-Origin-Resource-Policy": "same-origin",
        ]
    }
}

/// A scheme handler belongs to exactly one web view and navigation. WebKit may
/// synchronously cancel a task from any response callback. Never call it again.
@MainActor
final class WebBundleSchemeHandler: NSObject, WKURLSchemeHandler {
    let bundle: WebBundle
    let files: DesktopFiles
    weak var page: WKWebView?
    var failed: () -> Void = {}
    var trace: (HTTPURLResponse, Data) -> Void = { _, _ in }
    var adapterReady = false
    private var active: [ObjectIdentifier: Task<Void, Never>] = [:]
    private var started = false

    init(bundle: WebBundle, files: DesktopFiles) {
        self.bundle = bundle
        self.files = files
    }

    func webView(_ webView: WKWebView, start task: any WKURLSchemeTask) {
        let key = ObjectIdentifier(task)
        guard let url = task.request.url, webView === page, task.request.httpMethod == "GET",
              allowed(url, request: task.request) else {
            task.didFailWithError(URLError(.unsupportedURL))
            return
        }
        active[key] = Task { [weak self] in
            guard let self else { return }
            defer { active[key] = nil }
            do {
                let reply = try await response(url, request: task.request)
                try await deliver(reply, url: url, to: task)
            } catch {
                if !Task.isCancelled { task.didFailWithError(URLError(.resourceUnavailable)) }
            }
        }
    }

    private func allowed(_ url: URL, request: URLRequest) -> Bool {
        if url == WebBundle.start && !started { started = true; return true }
        guard started, url != WebBundle.start, url.path != "/index.html" else { return false }
        if let main = request.mainDocumentURL, !DesktopHost.document(main) { return false }
        return true
    }

    private func response(_ url: URL, request: URLRequest) async throws -> WebBundle.Reply {
        if url.path(percentEncoded: true).hasPrefix("/v1/web/") {
            guard adapterReady, let current = page?.url, DesktopHost.document(current) else { throw WatchIssue.denied }
            let handle = try await files.open(url)
            return try files.asset(handle).response(request.value(forHTTPHeaderField: "Range"))
        }
        if url.absoluteString == "checklist-app://localhost/main.js" {
            while !adapterReady { try await Task.sleep(for: .milliseconds(5)) }
        }
        let reply = bundle.reply(for: url)
        if reply.status != 200, url.path.hasSuffix(".js") || url.path.hasSuffix(".wasm") { failed() }
        return reply
    }

    private func deliver(_ reply: WebBundle.Reply, url: URL, to task: any WKURLSchemeTask) async throws {
        guard let response = HTTPURLResponse(url: url, statusCode: reply.status, httpVersion: "HTTP/1.1",
                                             headerFields: reply.headers) else { throw WatchIssue.changed }
        try Task.checkCancellation()
        trace(response, reply.body)
        task.didReceive(response)
        let bytes = reply.body
        for offset in stride(from: bytes.startIndex, to: bytes.endIndex, by: 256 * 1024) {
            try Task.checkCancellation()
            task.didReceive(bytes[offset..<min(bytes.endIndex, offset + 256 * 1024)])
            await Task.yield()
        }
        try Task.checkCancellation()
        task.didFinish()
    }

    func webView(_ webView: WKWebView, stop task: any WKURLSchemeTask) {
        active.removeValue(forKey: ObjectIdentifier(task))?.cancel()
    }

    func close() {
        page = nil
        active.values.forEach { $0.cancel() }
        active.removeAll()
        files.close()
    }
}
