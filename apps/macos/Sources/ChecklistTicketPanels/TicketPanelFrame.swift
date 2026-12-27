import ChecklistStyle
import ChecklistTicketIntents
import ChecklistTrustedControls
import Foundation
import SwiftUI

/// Strips Unicode bidirectional override/isolate marks from untrusted display text.
package enum TicketPanelText {
    package static func plain(_ text: String) -> String {
        String(text.unicodeScalars.filter { scalar in
            let value = scalar.value
            let isBidi = (0x202A...0x202E).contains(value)
                || (0x2066...0x2069).contains(value)
                || value == 0x200E || value == 0x200F || value == 0x061C
            return !isBidi
        })
    }
}

/// Computes bounded quick-panel placement inside the page area so no page anchor can cover native chrome.
package enum TicketPanelPlacement {
    package static func clamped(anchor: TicketAnchor, panelSize: CGSize, pageBounds: CGSize) -> CGPoint {
        let margin: CGFloat = 8
        let maxX = max(margin, pageBounds.width - panelSize.width - margin)
        let maxY = max(margin, pageBounds.height - panelSize.height - margin)
        let x = min(maxX, max(margin, CGFloat(anchor.x)))
        let preferredY = CGFloat(anchor.y + anchor.height + 4)
        let y = min(maxY, max(margin, preferredY))
        return CGPoint(x: x, y: y)
    }
}

/// Native frame shared by sheets and quick panels opened from the shared page.
/// Shares one `StripGuard` timeline across all `CommitButton` controls in the frame.
package struct TicketPanelFrame<Content: View>: View {
    private let key: String
    private let title: String
    private let entry: CommitEntry
    private let close: () -> Void
    private let content: Content
    @State private var gate = StripGuard()

    package init(
        key: String,
        title: String,
        entry: FormEntry = .page,
        close: @escaping () -> Void,
        @ViewBuilder content: () -> Content
    ) {
        self.key = TicketPanelText.plain(key)
        self.title = TicketPanelText.plain(title)
        self.entry = entry == .page ? .page : .native
        self.close = close
        self.content = content()
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            header
            Divider()
            content
                .environment(\.commitEntry, entry)
                .environment(\.commitGuard, gate)
        }
        .padding(Spacing.section)
        .background(StripSurface(gate: gate))
        .onAppear { gate.current = { true } }
    }

    private var header: some View {
        HStack(alignment: .firstTextBaseline, spacing: Spacing.small) {
            if !key.isEmpty {
                Text(verbatim: key)
                    .checklistFont(.codeCaption)
                    .foregroundStyle(Color.checklistSecondaryText)
            }
            Text(verbatim: title)
                .checklistFont(.sectionTitle)
                .accessibilityAddTraits(.isHeader)
            Spacer(minLength: Spacing.small)
            Button("Close", action: close)
                .keyboardShortcut(.cancelAction)
        }
    }
}
