import ChecklistTrustedControls
import os
import WebKit

/// One mouse or key event that the app itself saw for its web view. It serves one request of the page.
@MainActor
package struct PagePress {
    package var genuine: @MainActor (NSEvent) -> Bool = PagePress.fromDevice
    private var time: TimeInterval?

    package init() {}

    package mutating func began(_ event: NSEvent) {
        let repeated = event.type == .keyDown && event.isARepeat
        time = !repeated && genuine(event) ? event.timestamp : nil
    }

    /// The page hears a click when the button goes up. A long hold still belongs to the event that began it.
    package mutating func ended(_ event: NSEvent) { time = time != nil && genuine(event) ? event.timestamp : nil }

    package mutating func take(at now: TimeInterval = ProcessInfo.processInfo.systemUptime) -> Bool {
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

/// The web view of every shared page. WebKit may not open a separate surface over the host buttons, and a page may not take the
/// keyboard from the app: a script that sets a focus would make this view the first responder, and the next letters of a note would
/// go to the page as its keys. A click and Tab go through AppKit and lead into the page as ever.
package final class MediaBrowser: WKWebView {
    package var press = PagePress()
    /// The owner did something in the page that can change what it shows.
    package var stirred: () -> Void = {}
    private var watch: NSKeyValueObservation?
    /// Something of the app uses the keyboard. The page sets its focus all the same, so the owner comes back to the right place.
    package private(set) var isGuest = false

    package override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        watch = window?.observe(\.firstResponder, options: [.initial]) { [weak self] window, _ in
            MainActor.assumeIsolated { self?.follow(window.firstResponder) }
        }
    }

    private func follow(_ holder: NSResponder?) {
        guard isGuest != isUsed(holder) else { return }
        isGuest.toggle()
        // The switch of WebKit for this. It has no public name, and the public ways come too late: the field has lost the keyboard then.
        guard responds(to: Self.quiet) else { return Self.missing }
        setValue(isGuest, forKey: "shouldSuppressFirstResponderChanges")
    }

    /// Somebody types, has chosen a button of the strip, or went to something with Tab. All else only holds the keyboard for the window:
    /// SwiftUI gives it to the edge of the sidebar at the start, and a click beside the rows to their list. A page that opens then needs it.
    private func isUsed(_ holder: NSResponder?) -> Bool {
        switch holder {
        case let view as NSView where view.isDescendant(of: self): false
        case is NSText: true
        case let button as DecisionButton: !button.isAtRest
        case is NSView: NSApplication.shared.currentEvent.map { $0.type == .keyDown && $0.keyCode == 48 } ?? false
        default: false
        }
    }

    private static let quiet = NSSelectorFromString("_setShouldSuppressFirstResponderChanges:")
    private static let log = Logger(subsystem: "org.checklist.app", category: "SharedPage")
    /// One line for the whole run of the app.
    private static let missing: Void = log.notice("This macOS cannot keep the keyboard out of a page")

    package override func mouseDown(with event: NSEvent) { press.began(event); stirred(); super.mouseDown(with: event) }
    package override func mouseUp(with event: NSEvent) { press.ended(event); stirred(); super.mouseUp(with: event) }
    package override func keyDown(with event: NSEvent) { press.began(event); stirred(); super.keyDown(with: event) }
    package override func keyUp(with event: NSEvent) { press.ended(event); super.keyUp(with: event) }
    /// The end of a swipe comes as an event without a distance.
    package override func scrollWheel(with event: NSEvent) {
        if event.scrollingDeltaX != 0 || event.scrollingDeltaY != 0 { stirred() }
        super.scrollWheel(with: event)
    }

    package static let isolation = """
        for (const name of ["dragstart", "contextmenu"]) {
          window.addEventListener(name, event => event.preventDefault(), true);
        }
        window.addEventListener("pointerover", event => {
          for (const node of event.composedPath()) node.removeAttribute?.("title");
        }, true);
        """

    package override func menu(for event: NSEvent) -> NSMenu? { nil }
    package override func willOpenMenu(_ menu: NSMenu, with event: NSEvent) { menu.cancelTracking() }
    package override func addToolTip(_ rect: NSRect, owner: Any, userData data: UnsafeMutableRawPointer?) -> NSView.ToolTipTag { 0 }
}
