import AppKit
import ChecklistStyle
import ChecklistTicketIntents
import Foundation
import SwiftUI

package enum TicketRowMenuAction: Equatable, Sendable {
    case open
    case preview
    case cleanup
    case copyKey
}

/// Represents one open native row menu with its monotonic open timestamp.
/// No item is preselected, and any choice in the first 400 ms is ignored so a hostile page cannot hijack a press.
package struct TicketRowMenuState: Equatable, Identifiable, Sendable {
    package static let settleSeconds: TimeInterval = 0.400

    package let id: UUID
    package let intent: RowMenuIntent
    package let openedAt: TimeInterval

    package init(intent: RowMenuIntent, openedAt: TimeInterval, id: UUID = UUID()) {
        self.id = id
        self.intent = intent
        self.openedAt = openedAt
    }

    package func acceptsChoice(at now: TimeInterval) -> Bool {
        now >= openedAt + Self.settleSeconds
    }
}

/// Native row menu shown for `row_menu`: offers ticket actions, with no default selection and 400 ms settle.
package struct TicketRowMenuView: View {
    private let state: TicketRowMenuState
    private let choose: (TicketRowMenuAction) -> Void
    private let dismiss: () -> Void

    package init(
        state: TicketRowMenuState,
        choose: @escaping (TicketRowMenuAction) -> Void,
        dismiss: @escaping () -> Void
    ) {
        self.state = state
        self.choose = choose
        self.dismiss = dismiss
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            Text(verbatim: TicketPanelText.plain(state.intent.key.rawValue))
                .checklistFont(.codeCaption)
                .foregroundStyle(Color.checklistSecondaryText)
                .accessibilityAddTraits(.isStaticText)
            Divider()
            Button("Open") { choose(.open) }
                .buttonStyle(.plain)
            Button("Preview evidence") { choose(.preview) }
                .buttonStyle(.plain)
            Button("Archive cleanup…") { choose(.cleanup) }
                .buttonStyle(.plain)
            Button("Copy Key") { choose(.copyKey) }
                .buttonStyle(.plain)
            Divider()
            Button("Cancel", action: dismiss)
                .buttonStyle(.plain)
                .keyboardShortcut(.cancelAction)
        }
        .padding(Spacing.control)
        .frame(minWidth: 160, alignment: .leading)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 8))
        .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(.separator))
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Actions for \(TicketPanelText.plain(state.intent.key.rawValue))")
    }
}
