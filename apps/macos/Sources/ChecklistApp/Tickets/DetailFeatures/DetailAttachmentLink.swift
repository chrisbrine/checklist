import ChecklistOwner
import ChecklistTransport
import Foundation

package struct DetailAttachmentLink: Identifiable, Sendable {
    package let id: OpaqueID
    package let ticket: WatchID
    package let revision: Int64
    package let record: WatchValue

    init?(_ row: WatchValue, ticket: WatchID) {
        guard let id = row["id"].string ?? row["attachment_id"].string, !id.isEmpty,
              let revision = row["revision"].integer, revision >= 0,
              row["project_id"].string.opaqueID == ticket.project.opaqueID,
              row["task_id"].string.opaqueID == ticket.id.opaqueID else { return nil }
        self.id = id.opaqueID
        self.revision = revision
        self.ticket = ticket
        record = row
    }

    package var title: String { record.text("name", "filename") ?? id.rawValue }

    package var journal: DraftScope {
        .init(projectID: ticket.project, form: "detail-attachment:" + Data(id.rawValue.utf8).ownerDigest)
    }

    package var actions: [DetailAttachmentUpdate.Action] {
        var list: [DetailAttachmentUpdate.Action] = [.describe, record["unlinked"].bool == true ? .restoreLink : .unlink]
        if record["mode"].string == "managed" {
            list.append(record["keep_original"].bool == true ? .releaseOwnHold : .keepOriginal)
        }
        return list
    }

    package func read(using client: ChecklistClient) async throws -> Self {
        try await Self.read(id: id, ticket: ticket, using: client)
    }

    package static func read(id: OpaqueID, ticket: WatchID, using client: ChecklistClient) async throws -> Self {
        let args = [URLQueryItem(name: "project_id", value: ticket.project), .init(name: "attachment_id", value: id.rawValue)]
        let row = try await client.ownerRead(["v1", "queries", "attachment_read"], project: ticket.project, arguments: args)
        return try exact(row, id: id, ticket: ticket)
    }

    package static func exact(_ row: WatchValue, id: OpaqueID, ticket: WatchID) throws -> Self {
        guard let link = Self(row, ticket: ticket), link.id == id else { throw WatchIssue.changed }
        return link
    }
}

package struct DetailAttachmentUpdate: Codable, Equatable, Sendable {
    package var action = Action.describe
    package var description = ""
    package let revision: Int64

    package init(action: Action = .describe, description: String = "", revision: Int64) {
        self.action = action
        self.description = description
        self.revision = revision
    }

    package enum Action: String, Codable, Sendable {
        case describe, unlink, restoreLink = "restore_link", keepOriginal = "keep_original", releaseOwnHold = "release_own_hold"

        package var label: String {
            switch self {
            case .describe: "Update description"
            case .unlink: "Unlink attachment"
            case .restoreLink: "Restore link"
            case .keepOriginal: "Keep original"
            case .releaseOwnHold: "Release keep-original hold"
            }
        }
    }

    package var valid: Bool { description.utf8.count <= 4_000 }

    package func ownerAction(on link: DetailAttachmentLink, using client: ChecklistClient) throws -> OwnerAction {
        guard valid else { throw ClientError.invalidRequest }
        var fields: [String: WatchValue] = [
            "attachment_id": .string(link.id.rawValue), "expected_revision": .integer(revision),
            "action": .string(action.rawValue),
        ]
        if action == .describe && !description.isEmpty { fields["description"] = .string(description) }
        return try OwnerAction("attachment_update", project: link.ticket.project,
                               subject: link.journal.form, fields: fields) {
            let current = try await link.read(using: client)
            guard current.revision == revision, current.actions.contains(action) else { throw WatchIssue.changed }
        }
    }
}
