import ChecklistSharedWeb
import ChecklistWorkspaceAdminHost
import Foundation

struct AdminCase: Decodable {
    let area: String
    let draft: String
    let field: String
    let proposal: String

    static func load() throws -> [Self] {
        let url = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("Shared/workspace-admin-cases.json")
        return try JSONDecoder().decode([Self].self, from: Data(contentsOf: url))
    }
}

@MainActor
final class FixtureDesk: AdminDesk {
    let item: AdminCase
    let area: AdminArea
    var projectID: String? = "p"
    var authorized = true
    var title = "Initial"
    var reads = 0
    var saves = 0
    var proposals = 0
    var ends = 0
    var beforeReply: @MainActor () async -> Void = {}

    init(_ item: AdminCase) throws {
        guard let area = AdminArea(rawValue: item.area) else { throw PageRefusal() }
        self.item = item
        self.area = area
    }

    private func snapshot(_ status: AdminStatus) throws -> AdminSnapshot {
        try AdminSnapshot(display: ["name": title], drafts: [item.draft: [item.field: 12]],
                          proposals: [item.proposal], status: status)
    }

    func read() async throws -> AdminSnapshot {
        reads += 1
        await beforeReply()
        return try snapshot(.ready)
    }

    func draft(_ name: String, values: [String: String]) async throws -> AdminSnapshot {
        guard name == item.draft, let value = values[item.field] else { throw PageRefusal() }
        saves += 1
        title = value
        return try snapshot(.saved)
    }

    func propose(_ name: String) async throws -> AdminSnapshot {
        guard name == item.proposal else { throw PageRefusal() }
        proposals += 1
        await beforeReply()
        return try snapshot(.recorded)
    }

    func end() { ends += 1 }
}
