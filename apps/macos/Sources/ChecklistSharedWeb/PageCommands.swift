import AppKit
import ChecklistPageBrowser
import SwiftUI
import WebKit

@MainActor @Observable
package final class PageCommands {
    /// What the app may ask of a page, and the draft that it tells. None of them decides anything.
    package enum Call: String {
        case refresh, move, select, find, back, draft, showField = "show_field"
        /// The owner goes into the page with it, also out of a note, so the page gets the keyboard.
        var leads: Bool { [.move, .find, .back, .showField].contains(self) }
    }

    package weak var page: WKWebView? { didSet { isOpen = false } }
    @ObservationIgnored private var isOpen = false
    @ObservationIgnored var waiting: [(call: Call, json: String, isQuiet: Bool)] = []
    package var window: NSWindow? { page?.window }
    var finding = false
    var query = ""
    private let hasSearch: Bool

    /// `hasSearch`: ⌘F goes to the search field of the page. Else a bar searches the text on the screen.
    package init(hasSearch: Bool = false) { self.hasSearch = hasSearch }

    package func find() { if hasSearch { ask(.find) } else { finding = true } }

    /// `json`: the one argument. A page that is still opening gets the call when it stands on the screen: a script that comes
    /// earlier runs in the empty document before the page and is lost with it. `isQuiet`: the keyboard stays where it is.
    package func ask(_ call: Call, _ json: String = "null", isQuiet: Bool = false) {
        guard isOpen, let page else { return waiting.append((call, json, isQuiet)) }
        if call.leads, !isQuiet { page.window?.makeFirstResponder(page) }
        page.callAsyncJavaScript("globalThis.__checklistPage?.[name]?.(JSON.parse(json))", arguments: ["name": call.rawValue, "json": json],
                                 in: nil, in: .page, completionHandler: nil)
    }

    /// The page shows its first content and follows the live changes.
    func opened() {
        isOpen = true
        let calls = waiting
        waiting = []
        calls.forEach { ask($0.call, $0.json, isQuiet: $0.isQuiet) }
    }

    func disconnected(from expected: WKWebView? = nil) {
        if let expected, let current = page, current !== expected { return }
        page = nil
        waiting.removeAll()
        finding = false
    }

    package func back() {
        window?.makeFirstResponder(page)
        page?.evaluateJavaScript("document.getElementById('back').click()")
    }
    package func refresh() { page?.evaluateJavaScript("document.getElementById('refresh').click()") }
    func next() { page?.find(query, configuration: WKFindConfiguration()) { _ in } }
}

struct PageFindBar: View {
    @Bindable var commands: PageCommands
    @FocusState private var findFocus: Bool

    var body: some View {
        HStack {
            TextField("Find on page", text: $commands.query)
                .focused($findFocus).onSubmit(commands.next).onAppear { findFocus = true }
            Button("Next", action: commands.next)
            Button("Done") { commands.finding = false }.keyboardShortcut(.cancelAction)
        }.padding(6)
    }
}

extension SharedPage {
    /// One non-persistent `WKWebsiteDataStore` shared per window and authenticated client.
    @MainActor
    package final class WebStore {
        private var current: (client: ObjectIdentifier, store: WKWebsiteDataStore)?

        package init() {}

        package func store(for client: AnyObject) -> WKWebsiteDataStore {
            let id = ObjectIdentifier(client)
            if let current, current.client == id { return current.store }
            let store = WKWebsiteDataStore.nonPersistent()
            current = (id, store)
            return store
        }

        package func reset() { current = nil }
    }

    /// Observes `NSWindow.didChangeOcclusionStateNotification` for hidden-window watchdog gating (CL-990).
    package struct WindowVisibility: NSViewRepresentable {
        package let changed: (Bool) -> Void
        package init(changed: @escaping (Bool) -> Void) { self.changed = changed }
        package func makeNSView(context: Context) -> NSView {
            let view = PageWindowObserver(); view.changed = changed; return view
        }
        package func updateNSView(_ view: NSView, context: Context) {
            (view as? PageWindowObserver)?.changed = changed
        }
    }
}
