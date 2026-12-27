import ChecklistOwner
import ChecklistTransport
import Foundation

package enum ProjectTaxonomyKind: String, CaseIterable, Identifiable {
    case status, tag

    package var id: Self { self }
    package var collection: String { rawValue + (self == .status ? "es" : "s") }
}

package struct ProjectTaxonomyRow: Sendable, Identifiable {
    package let kind: ProjectTaxonomyKind
    let project: String
    package let record: WatchValue

    package var recordID: String { record["id"].string ?? "" }
    package var id: OpaqueID { recordID.opaqueID }
    package var name: String { record.text("name") ?? recordID }
    package var category: String { record["category"].string ?? "" }
    var retired: Bool { record["retired"].bool == true }

    init(_ row: WatchValue, kind: ProjectTaxonomyKind, project: String) throws {
        guard let id = row["id"].string, !id.isEmpty, row["project_id"].string.opaqueID == project.opaqueID else {
            throw ClientError.invalidResponse
        }
        _ = try row.requiredRevision()
        self.kind = kind
        self.project = project
        self.record = row
    }

    func revisionFields() throws -> [String: WatchValue] {
        [kind.rawValue + "_id": .string(recordID), "expected_revision": .integer(try record.requiredRevision())]
    }

    package func command(_ action: String, fields: [String: WatchValue] = [:], over channel: ProjectSettingsClient) throws -> ProjectCommand {
        let arguments = try fields.merging(revisionFields()) { _, current in current }
        return ProjectCommand(method: kind.rawValue + "_" + action, project: project, subject: recordID, fields: arguments) {
            try await verify(over: channel)
        }
    }

    func verify(over channel: ProjectSettingsClient) async throws {
        let taxonomy = try await channel.read("taxonomy", project: project)
        guard try taxonomy.requireArray(kind.collection).contains(record) else { throw ClientError.stale }
    }
}

package struct ProjectTaxonomySnapshot {
    package let rows: [ProjectTaxonomyRow]

    package init(_ value: WatchValue, project: String) throws {
        rows = try ProjectTaxonomyKind.allCases.flatMap { kind in
            try value.requireArray(kind.collection).map { try ProjectTaxonomyRow($0, kind: kind, project: project) }
        }
    }

    package func rows(_ kind: ProjectTaxonomyKind) -> [ProjectTaxonomyRow] {
        rows.filter { $0.kind == kind && !$0.retired }
            .sorted { ($0.record["sort_order"].integer ?? 0, $0.name) < ($1.record["sort_order"].integer ?? 0, $1.name) }
    }
}

package struct StatusRetirementTicket: Identifiable, Equatable, Sendable {
    let recordID: String
    package let key: String
    package let title: String
    package let revision: Int64
    package var id: OpaqueID { recordID.opaqueID }

    init(_ row: WatchValue, status: ProjectTaxonomyRow) throws {
        guard row["project_id"].string.opaqueID == status.project.opaqueID,
              row["status_id"].string.opaqueID == status.recordID.opaqueID else { throw ClientError.invalidResponse }
        recordID = try row.requiredText("id")
        key = try row.requiredText("key")
        title = try row.requiredText("title")
        revision = try row.requiredRevision()
    }

    package static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.id == rhs.id && lhs.key == rhs.key && lhs.title == rhs.title && lhs.revision == rhs.revision
    }
}

package struct StatusRetirement: Sendable {
    package let status: ProjectTaxonomyRow
    package let tickets: [StatusRetirementTicket]

    package static func load(_ status: ProjectTaxonomyRow, over channel: ProjectSettingsClient) async throws -> Self {
        try await status.verify(over: channel)
        async let active = list(status, surface: .current, over: channel)
        async let archived = list(status, surface: .archived, over: channel)
        async let trashed = list(status, surface: .trash, over: channel)
        let tickets = try await active + archived + trashed
        guard tickets.count == Set(tickets.map(\.id)).count else { throw ClientError.stale }
        return Self(status: status, tickets: tickets)
    }

    package func command(target: ProjectTaxonomyRow?, over channel: ProjectSettingsClient) throws -> ProjectCommand {
        let extra = try remap(to: target)
        var command = try status.command("retire", fields: extra, over: channel)
        if let target {
            command.verifyExtra = {
                let current = try await Self.load(status, over: channel)
                guard current.tickets == tickets else { throw ClientError.stale }
                try await target.verify(over: channel)
            }
        }
        return command
    }

    private func remap(to target: ProjectTaxonomyRow?) throws -> [String: WatchValue] {
        guard let target else {
            guard tickets.isEmpty else { throw ClientError.invalidRequest }
            return [:]
        }
        guard target.kind == .status, target.project.opaqueID == status.project.opaqueID, target.id != status.id,
              target.category == status.category, !target.retired else { throw ClientError.invalidRequest }
        let revisions = Dictionary(uniqueKeysWithValues: tickets.map { ($0.recordID, WatchValue.integer($0.revision)) })
        return ["remap_target_status_id": .string(target.recordID), "expected_task_revisions": .object(revisions)]
    }

    private static func list(
        _ status: ProjectTaxonomyRow, surface: StatusRetirementSurface, over channel: ProjectSettingsClient
    ) async throws -> [StatusRetirementTicket] {
        let base = try surface.query(status: status.recordID)
        var cursor: String?
        var encountered = Set<OpaqueID>()
        var rows: [StatusRetirementTicket] = []
        repeat {
            let arguments = base + (cursor.map { [URLQueryItem(name: "cursor", value: $0)] } ?? [])
            let response = try await channel.read("tickets", project: status.project, arguments: arguments)
            let page = surface == .trash ? response["tickets_page"] : response
            rows += try page.requireArray("tasks").map { try StatusRetirementTicket($0, status: status) }
            cursor = page["next_cursor"].string
            if let cursor, !encountered.insert(cursor.opaqueID).inserted { throw ClientError.invalidResponse }
            guard page["has_more"].bool == (cursor != nil) else { throw ClientError.invalidResponse }
        } while cursor != nil
        return rows
    }
}

private enum StatusRetirementSurface {
    case current, archived, trash

    func query(status: String) throws -> [URLQueryItem] {
        let selection = try JSONEncoder().encode([status])
        var result = [URLQueryItem(name: "status_ids", value: String(decoding: selection, as: UTF8.self))]
        if self == .trash {
            // The server takes a filter only as canonical JSON, with its names in order. It refuses any other text with 400.
            let view = ["group_by": "none", "order_by": "manual", "status_filter": "all", "surface": "trash", "tag_filter": "all"]
            let encoder = JSONEncoder()
            encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
            let filter = try encoder.encode(["view": view]).base64EncodedString()
                .replacingOccurrences(of: "+", with: "-")
                .replacingOccurrences(of: "/", with: "_")
                .replacingOccurrences(of: "=", with: "")
            result.append(.init(name: "filter", value: filter))
        } else {
            result.append(.init(name: "archived", value: self == .archived ? "true" : "false"))
            result.append(.init(name: "fields", value: #"["project_id","title","status_id"]"#))
        }
        return result
    }
}
