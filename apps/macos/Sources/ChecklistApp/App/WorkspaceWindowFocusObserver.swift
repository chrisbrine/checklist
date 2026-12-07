import AppKit
import SwiftUI

struct WorkspaceWindowFocusObserver: NSViewRepresentable {
    let didFocus: () -> Void

    func makeNSView(context: Context) -> WorkspaceWindowFocusView {
        WorkspaceWindowFocusView(didFocus: didFocus)
    }

    func updateNSView(_ view: WorkspaceWindowFocusView, context: Context) {
        view.didFocus = didFocus
    }
}

final class WorkspaceWindowFocusView: NSView {
    var didFocus: () -> Void

    init(didFocus: @escaping () -> Void) {
        self.didFocus = didFocus
        super.init(frame: .zero)
    }

    required init?(coder: NSCoder) { return nil }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        NotificationCenter.default.removeObserver(self, name: NSWindow.didBecomeKeyNotification, object: nil)
        guard let window else { return }
        NotificationCenter.default.addObserver(self, selector: #selector(windowBecameKey),
                                               name: NSWindow.didBecomeKeyNotification, object: window)
        if window.isKeyWindow { didFocus() }
    }

    @objc private func windowBecameKey() { didFocus() }
}
