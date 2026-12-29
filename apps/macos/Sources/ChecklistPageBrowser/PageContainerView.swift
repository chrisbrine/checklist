import AppKit
import SwiftUI
import WebKit

/// Observes `NSWindow.didChangeOcclusionStateNotification` for hidden-window watchdog gating (CL-990).
@MainActor
package final class PageWindowObserver: NSView {
    package var changed: (Bool) -> Void = { _ in }

    deinit { NotificationCenter.default.removeObserver(self) }

    package override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        let center = NotificationCenter.default
        center.removeObserver(self, name: NSWindow.didChangeOcclusionStateNotification, object: nil)
        if let window {
            center.addObserver(self, selector: #selector(updateVisibility),
                               name: NSWindow.didChangeOcclusionStateNotification, object: window)
        }
        updateVisibility()
    }

    @objc private func updateVisibility() {
        // AppKit can attach the view during a SwiftUI update.
        Task { @MainActor [weak self] in
            guard let self else { return }
            changed(window?.occlusionState.contains(.visible) == true)
        }
    }
}

/// Holds a live `MediaBrowser` (`WKWebView`) across tab switches by detaching it from the view hierarchy
/// when inactive rather than destroying its WebContent process and compiled Wasm state.
@MainActor
package final class PageContainerView: NSView {
    package private(set) var page: MediaBrowser?
    private var active = true

    package func attach(_ browser: MediaBrowser, active: Bool) {
        if let previous = page, previous !== browser { previous.removeFromSuperview() }
        page = browser
        self.active = active
        if active { mount(browser) }
    }

    package func setActive(_ next: Bool, ready: Bool) {
        guard active != next else { return }
        active = next
        guard let page else { return }
        if next {
            mount(page)
            if ready, !page.isGuest, let window, window.firstResponder !== page {
                window.makeFirstResponder(page)
            }
        } else {
            page.removeFromSuperview()
        }
    }

    package func detach() {
        page?.removeFromSuperview()
        page = nil
    }

    private func mount(_ browser: MediaBrowser) {
        browser.frame = bounds
        browser.autoresizingMask = [.width, .height]
        if browser.superview !== self { addSubview(browser) }
    }
}
