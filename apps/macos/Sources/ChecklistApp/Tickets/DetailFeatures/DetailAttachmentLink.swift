import ChecklistOwner
import ChecklistTransport
import Foundation

struct DetailAttachmentLink: Identifiable, Sendable {
    let id: OpaqueID
    let ticket: WatchID
    let revision: Int64
    let record: WatchValue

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

    var title: String { record.text("name", "filename") ?? id.rawValue }

    var journal: DraftScope {
        .init(projectID: ticket.project, form: "detail-attachment:" + Data(id.rawValue.utf8).ownerDigest)
    }

    var actions: [DetailAttachmentUpdate.Action] {
        var list: [DetailAttachmentUpdate.Action] = [.describe, record["unlinked"].bool == true ? .restoreLink : .unlink]
        if record["mode"].string == "managed" {
            list.append(record["keep_original"].bool == true ? .releaseOwnHold : .keepOriginal)
        }
        return list
    }

    func read(using client: ChecklistClient) async throws -> Self {
        try await Self.read(id: id, ticket: ticket, using: client)
    }

    static func read(id: OpaqueID, ticket: WatchID, using client: ChecklistClient) async throws -> Self {
        let args = [URLQueryItem(name: "project_id", value: ticket.project), .init(name: "attachment_id", value: id.rawValue)]
        let row = try await client.ownerRead(["v1", "queries", "attachment_read"], project: ticket.project, arguments: args)
        return try exact(row, id: id, ticket: ticket)
    }

    static func exact(_ row: WatchValue, id: OpaqueID, ticket: WatchID) throws -> Self {
        guard let link = Self(row, ticket: ticket), link.id == id else { throw WatchIssue.changed }
        return link
    }
}

struct DetailAttachmentUpdate: Codable, Equatable, Sendable {
    var action = Action.describe
    var description = ""
    let revision: Int64

    enum Action: String, Codable, Sendable {
        case describe, unlink, restoreLink = "restore_link", keepOriginal = "keep_original", releaseOwnHold = "release_own_hold"

        var label: String {
            switch self {
            case .describe: "Update description"
            case .unlink: "Unlink attachment"
            case .restoreLink: "Restore link"
            case .keepOriginal: "Keep original"
            case .releaseOwnHold: "Release keep-original hold"
            }
        }
    }

    var valid: Bool { description.utf8.count <= 4_000 }

    func ownerAction(on link: DetailAttachmentLink, using client: ChecklistClient) throws -> OwnerAction {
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
