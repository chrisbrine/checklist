import AppKit
import SwiftUI

package struct WorkspaceWindowFocusObserver: NSViewRepresentable {
    let didFocus: () -> Void

    package init(didFocus: @escaping () -> Void) { self.didFocus = didFocus }

    package func makeNSView(context: Context) -> WorkspaceWindowFocusView {
        WorkspaceWindowFocusView(didFocus: didFocus)
    }

    package func updateNSView(_ view: WorkspaceWindowFocusView, context: Context) {
        view.didFocus = didFocus
    }
}

package final class WorkspaceWindowFocusView: NSView {
    var didFocus: () -> Void

    package init(didFocus: @escaping () -> Void) {
        self.didFocus = didFocus
        super.init(frame: .zero)
    }

    package required init?(coder: NSCoder) { return nil }

    package override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        NotificationCenter.default.removeObserver(self, name: NSWindow.didBecomeKeyNotification, object: nil)
        guard let window else { return }
        NotificationCenter.default.addObserver(self, selector: #selector(windowBecameKey),
                                               name: NSWindow.didBecomeKeyNotification, object: window)
        if window.isKeyWindow { didFocus() }
    }

    @objc private func windowBecameKey() { didFocus() }
}
