import Quartz
import SwiftUI

package struct EvidenceQuickLook: NSViewRepresentable {
    let url: URL

    package init(url: URL) { self.url = url }

    package func makeNSView(context: Context) -> QLPreviewView {
        let view = QLPreviewView(frame: .zero, style: .normal) ?? QLPreviewView()
        view.autostarts = true
        return view
    }

    package func updateNSView(_ view: QLPreviewView, context: Context) {
        view.previewItem = url as NSURL
    }

    package static func dismantleNSView(_ view: QLPreviewView, coordinator: ()) {
        view.previewItem = nil
        view.close()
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
