import Foundation

enum TicketBulkMode: Identifiable {
    case edit([TicketBulkTarget])
    case undo(TicketBulkReceipt)
    case recover

    var id: String { title }

    var title: String {
        switch self {
        case .edit: "Change tickets"
        case .undo: "Undo ticket changes"
        case .recover: "Recover bulk changes"
        }
    }

    var targets: [TicketBulkTarget] {
        switch self {
        case .edit(let targets): targets
        case .undo(let receipt): receipt.targets
        case .recover: []
        }
    }

    var isEdit: Bool { if case .edit = self { true } else { false } }
    var isRecovery: Bool { if case .recover = self { true } else { false } }
}
