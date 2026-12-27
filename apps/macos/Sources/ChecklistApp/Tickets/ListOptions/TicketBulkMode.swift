import Foundation

package enum TicketBulkMode: Identifiable, Sendable {
    case edit([TicketBulkTarget])
    case undo(TicketBulkReceipt)
    case recover

    package var id: String { title }

    package var title: String {
        switch self {
        case .edit: "Change tickets"
        case .undo: "Undo ticket changes"
        case .recover: "Recover bulk changes"
        }
    }

    package var targets: [TicketBulkTarget] {
        switch self {
        case .edit(let targets): targets
        case .undo(let receipt): receipt.targets
        case .recover: []
        }
    }

    package var isEdit: Bool { if case .edit = self { true } else { false } }
    package var isRecovery: Bool { if case .recover = self { true } else { false } }
}
