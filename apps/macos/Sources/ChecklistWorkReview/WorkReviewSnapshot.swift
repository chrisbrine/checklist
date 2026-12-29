import ChecklistOwner
import ChecklistTransport
import ChecklistWatchCore
import Foundation

public struct WorkReviewSnapshot: Sendable {
    public let ticket: WatchID
    package let task: WatchValue
    package let context: WatchValue
    package let health: WatchValue

    public init(ticket: WatchID, task: WatchValue, context: WatchValue, health: WatchValue) {
        self.ticket = ticket
        self.task = task
        self.context = context
        self.health = health
    }

    package var exactTicket: Bool {
        task["id"].string.opaqueID == ticket.id.opaqueID &&
            task["project_id"].string.opaqueID == ticket.project.opaqueID
    }

    package var revision: Int64? { task["revision"].integer }
    package var activeAttempt: String? { task.identifier("active_attempt_id") }
    package var manifest: String? { task.identifier("current_manifest_id") }
    package var isClosed: Bool {
        task["archived"].bool == true || task["trashed"].bool == true ||
            task["purged"].bool == true || ["done", "canceled", "cancelled"].contains(task["status_category"].string ?? "")
    }

    package var ownerAssigned: Bool {
        let planned = task["planned_assignee"]
        let assignment = planned == .null ? task["assignee"] : planned
        return task["assigned_owner"].bool == true || assignment.string == "human" || assignment["kind"].string == "human"
    }

    package var canStart: Bool {
        exactTicket && (ownerAssigned || manifest == nil) && !isClosed && activeAttempt == nil &&
            task["active_verification_request_id"] == .null && task["readiness"].string == "ready" &&
            ["queued", "blocked"].contains(task["status_category"].string ?? "") &&
            task["pickup_eligible"].bool != false && task["prerequisite_blockers"].array.isEmpty &&
            task["dependency_blockers"].array.isEmpty && task["disposition"].string != "superseded"
    }

    package var canAcknowledge: Bool {
        exactTicket && !isClosed && activeAttempt == nil && task["pending_policy_revision"].integer != nil
    }

    package func canRecordDecision(policy: WatchValue) -> Bool {
        let kind = task["kind"].string ?? "work"
        let override = policy["task_kind_overrides"].array.first { $0["kind"].string == kind }
        let allowed = override?["allow_human_decision_evidence"].bool ?? policy["allow_human_decision_evidence"].bool
        return kind == "question" || (ownerAssigned && allowed == true)
    }

    package func rows(_ collection: String) -> [WatchValue] {
        if case .object = context["collections"] {
            return context["collections"][collection].array.filter { OwnerTicketContext.contains($0, on: ticket) }
        }
        return context[collection].array.map(workRecord).filter(acceptsScopedRecord)
    }

    var recordedSubmissions: [WatchValue] {
        rows("manifests") + ["reviews", "review_requests", "findings"].flatMap { family in
            rows(family).compactMap { row in
                (row.identifier("manifest_id") ?? row.identifier("first_manifest_id")).map { .object(["id": .string($0)]) }
            }
        }
    }

    package func canWaive(_ finding: WatchValue) -> Bool {
        OwnerTicketContext.contains(finding, on: ticket) && finding["state"].string == "open" &&
            finding.identifier("id") != nil && (finding["revision"].integer ?? 0) > 0 &&
            context["collections"]["findings"].array.contains(finding)
    }

    func acceptsScopedRecord(_ value: WatchValue) -> Bool {
        value["project_id"].string.map { $0.opaqueID == ticket.project.opaqueID } != false &&
            value["task_id"].string.map { $0.opaqueID == ticket.id.opaqueID } != false
    }
}

package struct WorkReviewRecord: Identifiable, Sendable {
    package let id: OpaqueID
    package let raw: WatchValue

    package init?(_ value: WatchValue) {
        let record = workRecord(value)
        guard let id = record.identifier("id") else { return nil }
        self.id = id.opaqueID
        raw = record
    }
}

func workRecord(_ value: WatchValue) -> WatchValue {
    let fields = value["data"].fields
    guard !fields.isEmpty else { return value }
    // The outer history metadata supplies stable identity if a body omitted it.
    return .object(value.fields.merging(fields) { current, _ in current })
}

extension WatchValue {
    func identifier(_ field: String) -> String? {
        guard let value = self[field].string, !value.isEmpty else { return nil }
        return value
    }
}

package struct WorkArtifact: Hashable, Identifiable, Sendable {
    package let id: OpaqueID
    let sha256: String
    let revision: Int64
    let version: Int64?
    let name: String

    init?(_ record: WatchValue, for ticket: WatchID) {
        guard let value = record.identifier("id"), let sha = record.identifier("sha256"),
              record["task_id"].string.opaqueID == ticket.id.opaqueID,
              record["project_id"].string.opaqueID == ticket.project.opaqueID,
              record["mode"].string == "managed", record["availability"].string == "available",
              let revision = record["revision"].integer, revision > 0,
              sha.utf8.count == 64, sha.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) })
        else { return nil }
        id = value.opaqueID
        sha256 = sha
        self.revision = revision
        version = record["object_version"].integer
        name = record["name"].string ?? value
    }

    var reference: WatchValue {
        .object(["artifact_id": .string(id.rawValue), "sha256": .string(sha256)])
    }
}

package struct WorkReviewRequest: Equatable, Identifiable, Sendable {
    package let id: OpaqueID
    package let manifest: OpaqueID
    package let gate: String
    package let state: String
    package let revision: Int64
    package let raw: WatchValue

    package init?(_ value: WatchValue, ticket: WatchID, manifest: String) {
        guard let id = value.identifier("id"), let gate = value.identifier("gate"),
              let state = value.identifier("state"), let revision = value["revision"].integer, revision > 0,
              value["task_id"].string.opaqueID == ticket.id.opaqueID,
              value["project_id"].string.opaqueID == ticket.project.opaqueID,
              value["manifest_id"].string.opaqueID == manifest.opaqueID
        else { return nil }
        self.id = id.opaqueID
        self.manifest = manifest.opaqueID
        self.gate = gate
        self.state = state
        self.revision = revision
        raw = value
    }

    package var canPrepare: Bool { gate != "human_approval" && ["queued", "active", "blocked"].contains(state) }
    package var canRetry: Bool { gate != "human_approval" && ["blocked", "evidence_requested"].contains(state) }

    var label: String { gate.workLabel }
}

extension String {
    var workLabel: String { replacingOccurrences(of: "_", with: " ").capitalized }
    var workText: String { trimmingCharacters(in: .whitespacesAndNewlines) }
}
