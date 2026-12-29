import Quartz
import SwiftUI

package struct EvidenceQuickLook: NSViewRepresentable {
    let url: URL

    package init(url: URL) { self.url = url }

    package func makeCoordinator() -> Coordinator { Coordinator() }

    package func makeNSView(context: Context) -> QLPreviewView {
        let view = QLPreviewView(frame: .zero, style: .normal) ?? QLPreviewView()
        view.autostarts = true
        // By default Quick Look also closes the view with its window, and a second close aborts the app.
        // Only dismantleNSView closes this view. The coordinator empties it when its window goes away.
        view.shouldCloseWithWindow = false
        context.coordinator.view = view
        context.coordinator.lastURL = url
        view.previewItem = url as NSURL
        return view
    }

    package func updateNSView(_ view: QLPreviewView, context: Context) {
        guard !context.coordinator.closed, context.coordinator.lastURL != url else { return }
        context.coordinator.lastURL = url
        view.previewItem = url as NSURL
    }

    package static func dismantleNSView(_ view: QLPreviewView, coordinator: Coordinator) {
        coordinator.closed = true
        coordinator.lastURL = nil
        view.close()
    }

    /// SwiftUI can keep the view after its window or sheet is gone. An item left in it goes on playing.
    @MainActor
    package final class Coordinator {
        fileprivate weak var view: QLPreviewView?
        fileprivate var lastURL: URL?
        fileprivate var closed = false

        fileprivate init() {
            let center = NotificationCenter.default
            center.addObserver(self, selector: #selector(windowCloses), name: NSWindow.willCloseNotification, object: nil)
            center.addObserver(self, selector: #selector(sheetEnds), name: NSWindow.didEndSheetNotification, object: nil)
        }

        deinit {
            NotificationCenter.default.removeObserver(self)
        }

        @objc private func windowCloses(_ note: Notification) {
            if let window = view?.window, note.object as? NSWindow === window {
                closed = true
                lastURL = nil
                view?.previewItem = nil
            }
        }

        /// A sheet goes away without closing. Its parent reports the end, also for other sheets.
        @objc private func sheetEnds(_ note: Notification) {
            guard let window = view?.window, let parent = window.sheetParent, note.object as? NSWindow === parent else { return }
            if !parent.sheets.contains(window) {
                closed = true
                lastURL = nil
                view?.previewItem = nil
            }
        }
    }
}

public struct EvidencePlayback {
    package let image: (@MainActor (URL) -> AnyView)?
    package let comparison: (@MainActor ([URL]) -> AnyView?)?
    public init(image: (@MainActor (URL) -> AnyView)? = nil, comparison: (@MainActor ([URL]) -> AnyView?)? = nil) {
        self.image = image
        self.comparison = comparison
    }
}
public extension EnvironmentValues { @Entry var evidencePlayback = EvidencePlayback() }
