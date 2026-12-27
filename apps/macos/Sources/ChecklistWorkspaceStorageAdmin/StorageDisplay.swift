import ChecklistPreferences
import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation

/// The complete web payload. Neither a projection nor a native address is Encodable here.
struct StorageDisplay: Encodable {
    var scope = UUID().uuidString
    var title: String
    var groups: [StorageGroup]
}

struct StorageFact: Encodable {
    let label: String
    let value: String

    init(_ label: String, _ value: String) {
        self.label = label
        self.value = value
    }
}

struct StorageRow: Encodable {
    let title: String
    let detail: String
    var ref: String?
}

struct StorageGroup: Encodable {
    let title: String
    var detail: String?
    var tone: String?
    var facts: [StorageFact] = []
    var rows: [StorageRow] = []
    var selection: String?
    var editor: String?
    var values: [String: String] = [:]
    var actions: [String] = []

    mutating func add(_ label: String, _ value: String?) {
        if let value { facts.append(StorageFact(label, value)) }
    }

    mutating func show(_ source: WatchValue, _ keys: [String]) {
        for key in keys {
            add(key.storageLabel, source[key].display)
        }
    }
}

extension String {
    var storageLabel: String { replacingOccurrences(of: "_", with: " ").capitalized }
}

enum StorageChoice {
    case project(StorageProject)
    case backup(BackupRow)
    case missing(MissingStorageSelection)
    case receipt(String)
    case ticket(String)
    case job(String)
}

struct StoragePage {
    static let limit = 25
    var display: StorageDisplay
    var drafts: [String: [String: Int]] = [:]
    var choices: [String: StorageChoice] = [:]
    var actions: [String] { display.groups.flatMap(\.actions) }
    var page = 0
    var next: String?

    init(_ title: String, _ group: StorageGroup) {
        display = StorageDisplay(title: title, groups: [group])
    }

    mutating func append(_ group: StorageGroup) { display.groups.append(group) }

    mutating func edit(_ group: StorageGroup, limits: [String: Int]) {
        if let name = group.editor { drafts[name] = limits }
        append(group)
    }

    mutating func list(_ group: StorageGroup, items: [(StorageRow, StorageChoice?)], page: Int) {
        var group = group
        self.page = page
        let offset = page * Self.limit
        for (var row, choice) in items.dropFirst(offset).prefix(Self.limit) {
            if let choice, let name = group.selection {
                let ref = UUID().uuidString
                drafts[name] = ["ref": 36]
                choices[ref] = choice
                row.ref = ref
            }
            group.rows.append(row)
        }
        if page > 0 { group.actions.append("previous_page") }
        if offset + Self.limit < items.count { group.actions.append("next_page") }
        if items.isEmpty && group.detail == nil { group.detail = "Nothing to show." }
        append(group)
    }

    func snapshot(_ status: AdminStatus = .ready, _ message: String = "") throws -> AdminSnapshot {
        try AdminSnapshot(display: display, drafts: drafts, proposals: actions, status: status, message: message)
    }
}
