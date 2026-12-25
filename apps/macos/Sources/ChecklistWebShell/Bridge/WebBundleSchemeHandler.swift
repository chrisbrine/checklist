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

    public static func isIndex(_ url: URL) -> Bool { assetName(for: url) == "index.html" }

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

/// Serves `WebBundle` to the shell's WKWebView. Only GET requests reach a file.
@MainActor
public final class WebBundleSchemeHandler: NSObject, WKURLSchemeHandler {
    private let bundle: WebBundle

    public init(bundle: WebBundle) {
        self.bundle = bundle
    }

    public func webView(_ webView: WKWebView, start urlSchemeTask: any WKURLSchemeTask) {
        guard let url = urlSchemeTask.request.url else {
            urlSchemeTask.didFailWithError(URLError(.badURL))
            return
        }
        let method = urlSchemeTask.request.httpMethod ?? "GET"
        let reply = method == "GET" ? bundle.reply(for: url) : WebBundle.Reply(status: 405, headers: [:], body: Data())
        guard let response = HTTPURLResponse(url: url, statusCode: reply.status, httpVersion: "HTTP/1.1",
                                             headerFields: reply.headers) else {
            urlSchemeTask.didFailWithError(URLError(.cannotParseResponse))
            return
        }
        urlSchemeTask.didReceive(response)
        urlSchemeTask.didReceive(reply.body)
        urlSchemeTask.didFinish()
    }

    public func webView(_ webView: WKWebView, stop urlSchemeTask: any WKURLSchemeTask) {}
}
