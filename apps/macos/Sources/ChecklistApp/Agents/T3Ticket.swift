import ChecklistOverview
import ChecklistOwner
import ChecklistTransport
import ChecklistWatchCore
import Foundation

package struct T3Binding: Sendable {
    static let fields = ["environment_id", "machine_id", "model", "provider",
                         "provider_instance_id", "t3_project_id", "workspace_identity"]

    package let values: [String: String]
    package let digest: String
    package let machineLabel: String?
    package let projectLabel: String?

    init(_ preview: WatchValue) throws {
        let binding = preview["binding"]
        values = try Dictionary(uniqueKeysWithValues: Self.fields.map { ($0, try binding.requiredText($0)) })
        digest = try preview.requiredText("binding_digest")
        guard digest == (try Self.digest(of: values)), ["claude", "codex", "gemini"].contains(values["provider"] ?? "") else {
            throw ClientError.invalidResponse
        }
        machineLabel = preview["machine_label"].string
        projectLabel = preview["t3_project_label"].string
    }

    package static func digest(of values: [String: String]) throws -> String {
        let binding = try Dictionary(uniqueKeysWithValues: fields.map { field in
            guard let value = values[field] else { throw ClientError.invalidResponse }
            return (field, value)
        })
        return try CanonicalJSON.encode(JSONEncoder().encode(binding)).ownerDigest
    }

    package var expected: T3ExpectedStart {
        T3ExpectedStart(machine: values["machine_id"] ?? "", project: values["t3_project_id"] ?? "",
                        environment: values["environment_id"] ?? "")
    }
}

package struct T3ExpectedStart: Codable, Equatable, Sendable {
    package let machine: String
    package let project: String
    package let environment: String

    package init(machine: String, project: String, environment: String) {
        (self.machine, self.project, self.environment) = (machine, project, environment)
    }

    package static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.machine.opaqueID == rhs.machine.opaqueID && lhs.project.opaqueID == rhs.project.opaqueID &&
            lhs.environment.opaqueID == rhs.environment.opaqueID
    }

    package func startedThread(_ data: WatchValue) -> String? {
        guard data["state"].string == "started", data["machine_id"].string.opaqueID == machine.opaqueID,
              data["t3_project_id"].string.opaqueID == project.opaqueID,
              data["environment_id"].string.opaqueID == environment.opaqueID,
              let thread = data["thread_id"].string, T3Ticket.validLinkID(thread) else { return nil }
        return thread
    }
}

package struct T3Ticket: Sendable {
    package let id: WatchID
    package let revision: Int64?
    package let binding: T3Binding?
    package let reason: String?
    package let site: URL?
    package let thread: URL?

    package init(id: WatchID, ticket: WatchValue) {
        self.id = id
        let t3 = ticket["t3"]
        let exact = ticket["project_id"].string.opaqueID == id.project.opaqueID && ticket["id"].string.opaqueID == id.id.opaqueID
        revision = exact && AgentTicket.open(ticket["status_category"].string) &&
            ticket["archived"].bool != true && ticket["trashed"].bool != true
            ? try? ticket.requiredRevision() : nil
        binding = revision.flatMap { _ in try? T3Binding(t3["start_preview"]) }
        if !exact || t3 == .null || revision == nil || binding != nil {
            reason = nil
        } else {
            reason = t3["unavailable_reason"].string ?? "The T3 binding is unavailable. Agents can use Checklist through MCP."
        }
        let origin = exact ? t3["approved_origin"].string.flatMap { try? ServerOrigin($0) } : nil
        site = origin.flatMap { URL(string: $0.description) }
        let verified = t3["verified_thread"]
        if let origin, let environment = verified["environment_id"].string, let thread = verified["thread_id"].string,
           Self.validLinkID(environment), Self.validLinkID(thread) {
            let destination = origin.description + "/threads/" + environment + "/" + thread
            let hint = verified["link"]
            self.thread = hint == .null || hint.string == destination ? URL(string: destination) : nil
        } else {
            thread = nil
        }
    }

    static func validLinkID(_ id: String) -> Bool {
        (1...200).contains(id.utf8.count) && id != "." && id != ".." && id.utf8.allSatisfy {
            (48...57).contains($0) || (65...90).contains($0) || (97...122).contains($0) ||
            [45, 46, 95].contains($0)
        }
    }

    package static func draft(for id: WatchID) -> DraftScope {
        DraftScope(projectID: id.project, form: "t3-start:" + id.id)
    }

    package func action(using client: ChecklistClient) throws -> OwnerAction {
        guard let revision, let binding else { throw WatchIssue.changed }
        let fields: [String: WatchValue] = [
            "task_id": .string(id.id), "expected_revision": .integer(revision),
            "machine_id": .string(binding.expected.machine), "t3_project_id": .string(binding.expected.project),
            "binding_digest": .string(binding.digest),
        ]
        return try OwnerAction("t3_thread_start", project: id.project, subject: id.id, fields: fields) {
            let ticket = try await AgentTicket.read(id, using: client)
            let current = Self(id: id, ticket: ticket)
            guard current.revision == revision, current.binding?.digest == binding.digest else { throw WatchIssue.changed }
        }
    }
}
