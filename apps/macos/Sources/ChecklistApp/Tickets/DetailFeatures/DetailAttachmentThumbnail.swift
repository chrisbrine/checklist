import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ImageIO
import SwiftUI

package struct DetailAttachmentThumbnail: View {
    private let target: EvidenceTarget
    private let record: WatchValue
    private let client: ChecklistClient
    private let open: () -> Void
    @State private var requested = false
    @State private var thumbnail: CGImage?
    @State private var issue: String?

    package init(target: EvidenceTarget, record: WatchValue, client: ChecklistClient, open: @escaping () -> Void) {
        self.target = target
        self.record = record
        self.client = client
        self.open = open
    }

    package var body: some View {
        if record["preview_available"].bool == true, record["mime_type"].string?.hasPrefix("image/") == true {
            content.task(id: requested) { await load() }
        }
    }

    @ViewBuilder private var content: some View {
        if let thumbnail {
            Button(action: open) {
                Image(decorative: thumbnail, scale: 1).resizable().scaledToFit().frame(maxWidth: 160, maxHeight: 110)
            }
            .buttonStyle(.plain)
            .accessibilityLabel("Open preview of " + target.name)
        } else if requested {
            if let issue { Text(issue).checklistFont(.caption) }
            else { ProgressView().controlSize(.small) }
        } else {
            Button("Show thumbnail", systemImage: "photo") { requested = true }.buttonStyle(.link)
        }
    }

    private func load() async {
        guard requested else { return }
        do {
            let file = try await EvidenceReader(client: client).read(target, as: .preview, maximumBytes: 4 * 1024 * 1024)
            defer { file.discard() }
            try Task.checkCancellation()
            guard let source = CGImageSourceCreateWithURL(file.url as CFURL, nil),
                  let image = CGImageSourceCreateThumbnailAtIndex(source, 0, [
                    kCGImageSourceThumbnailMaxPixelSize: 320, kCGImageSourceCreateThumbnailFromImageAlways: true,
                    kCGImageSourceCreateThumbnailWithTransform: true,
                  ] as CFDictionary) else { throw WatchIssue.unsupported }
            try Task.checkCancellation()
            thumbnail = image
        } catch {
            if !Task.isCancelled { issue = ownerIssue(error) }
        }
    }
}
