import ChecklistStyle
import SwiftUI

package struct AgentPageButtons<Row: Sendable>: View {
    let pages: AgentPaging<Row>
    let loading: Bool
    let move: (AgentPageMove) -> Void

    package init(pages: AgentPaging<Row>, loading: Bool, move: @escaping (AgentPageMove) -> Void) {
        self.pages = pages
        self.loading = loading
        self.move = move
    }

    package var body: some View {
        HStack(spacing: Spacing.small) {
            if !pages.back.isEmpty {
                Button("Previous page", systemImage: "chevron.left") { move(.previous) }.labelStyle(.iconOnly)
            }
            if pages.page?.next != nil {
                Button("Next page", systemImage: "chevron.right") { move(.next) }.labelStyle(.iconOnly)
            }
        }
        .disabled(loading)
    }
}
