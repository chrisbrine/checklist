import AppKit
import ChecklistTransport
import ChecklistWebBridge
import WebKit

/// A thin macOS launcher for the shared Checklist frontend in a WKWebView. The page loads from
/// `checklist-app://localhost/` and reaches Checklist only through the native bridge.
@main
@MainActor
enum WebShellMain {
    private static let delegate = WebShellDelegate()

    static func main() {
        let app = NSApplication.shared
        app.setActivationPolicy(.regular)
        app.delegate = delegate
        app.run()
    }
}

@MainActor
final class WebShellDelegate: NSObject, NSApplicationDelegate {
    private var shell: WebShellWindow?

    func applicationDidFinishLaunching(_ notification: Notification) {
        let environment = ProcessInfo.processInfo.environment
        guard let root = Self.webAppDirectory(environment),
              let origin = try? ServerOrigin(environment["CHECKLIST_SERVER_ORIGIN"] ?? ServerOrigin.prefilled) else {
            Self.fail("Checklist could not find its web interface. Build it with apps/web/build.sh --target macos.")
            return
        }
        let backend = NativeWebBackend(client: ChecklistClient(origin: origin))
        shell = WebShellWindow(bundle: WebBundle(root: root), backend: backend)
        NSApp.activate()
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }

    /// `CHECKLIST_WEB_APP_DIR` for a development build, otherwise the app bundle's `Resources/WebApp`.
    static func webAppDirectory(_ environment: [String: String]) -> URL? {
        let candidates = [environment["CHECKLIST_WEB_APP_DIR"].map { URL(fileURLWithPath: $0, isDirectory: true) },
                          Bundle.main.resourceURL?.appendingPathComponent("WebApp", isDirectory: true)]
        return candidates.compactMap { $0 }.first { directory in
            FileManager.default.fileExists(atPath: directory.appendingPathComponent("index.html").path)
        }
    }

    private static func fail(_ text: String) {
        let alert = NSAlert()
        alert.messageText = "Checklist"
        alert.informativeText = text
        alert.runModal()
        NSApp.terminate(nil)
    }
}

/// One window: the web view, its scheme handler and the `checklist` message handler feeding the router.
@MainActor
final class WebShellWindow: NSObject, WKScriptMessageHandler, WKNavigationDelegate {
    private let window: NSWindow
    private let webView: WKWebView
    private let schemeHandler: WebBundleSchemeHandler
    private var router: WebBridgeRouter?

    init(bundle: WebBundle, backend: any WebBridgeBackend) {
        schemeHandler = WebBundleSchemeHandler(bundle: bundle)
        let configuration = WKWebViewConfiguration()
        configuration.setURLSchemeHandler(schemeHandler, forURLScheme: WebBundle.scheme)
        configuration.websiteDataStore = .nonPersistent()
        webView = WKWebView(frame: NSRect(x: 0, y: 0, width: 1100, height: 740), configuration: configuration)
        window = NSWindow(contentRect: webView.frame, styleMask: [.titled, .closable, .miniaturizable, .resizable],
                          backing: .buffered, defer: false)
        super.init()
        router = WebBridgeRouter(backend: backend) { [weak self] message in await self?.deliver(message) }
        configuration.userContentController.add(self, name: "checklist")
        webView.navigationDelegate = self
        window.title = "Checklist"
        window.contentView = webView
        window.setFrameAutosaveName("ChecklistWebShell")
        window.makeKeyAndOrderFront(nil)
        webView.load(URLRequest(url: WebBundle.start))
    }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
        guard message.frameInfo.isMainFrame, message.frameInfo.securityOrigin.protocol == WebBundle.scheme,
              let request = try? BridgeRequest(message: message.body), let router else { return }
        Task { await router.receive(request) }
    }

    /// Only the bundled page may load in this view; every other navigation is refused.
    func webView(_ webView: WKWebView, decidePolicyFor navigationAction: WKNavigationAction) async -> WKNavigationActionPolicy {
        navigationAction.request.url.flatMap(WebBundle.assetName(for:)) == "index.html" ? .allow : .cancel
    }

    private func deliver(_ message: [String: any Sendable]) async {
        _ = try? await webView.callAsyncJavaScript("globalThis.__checklistMacBridge?.deliver(message)",
                                                   arguments: ["message": message], contentWorld: .page)
    }
}
