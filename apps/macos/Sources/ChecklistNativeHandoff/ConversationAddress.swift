import ChecklistTransport
import Foundation

package struct ConversationAddress: Hashable, Sendable {
    let ticket: WatchID
    let session: OpaqueID
    let installation: OpaqueID
    let generation: Int64
    let revision: Int64

    package init?(ticket: WatchID, record: WatchValue) {
        guard record["project_id"].string.opaqueID == ticket.project.opaqueID,
              record["role"].string == "worker",
              let provider = record["provider"].string, ContinuationProvider(rawValue: provider) != nil,
              let session = try? record.requiredText("id"), let installation = try? record.requiredText("installation"),
              let generation = Self.generation(record["authorization_generation"]),
              let revision = try? record.requiredRevision() else { return nil }
        self.ticket = ticket
        self.session = session.opaqueID
        self.installation = installation.opaqueID
        self.generation = generation
        self.revision = revision
    }

    private static func generation(_ field: WatchValue) -> Int64? {
        guard let raw = field.string, let decimal = Int64(raw), decimal > 0, String(decimal) == raw else { return nil }
        return decimal
    }

    var readArguments: [String: String] {
        ["task_id": ticket.id, "session_id": session.rawValue, "installation": installation.rawValue,
         "authorization_generation": String(generation), "expected_revision": String(revision)]
    }

    var signedArguments: [String: WatchValue] {
        var fields = readArguments.mapValues(WatchValue.string)
        fields["expected_revision"] = .integer(revision)
        return fields
    }

    func matches(_ row: WatchValue) -> Bool {
        matchesScope(row) && row["task_id"].string.opaqueID == ticket.id.opaqueID &&
            row["installation"].string.opaqueID == installation && row["revision"].integer == revision &&
            Self.generation(row["authorization_generation"]) == generation
    }

    func matchesReceipt(_ row: WatchValue, basis: ConversationAccess.Basis) -> Bool {
        let (nextRevision, revisionOverflow) = basis.revision.addingReportingOverflow(1)
        let (nextGeneration, generationOverflow) = basis.generation.addingReportingOverflow(basis.operation == .disconnect ? 1 : 0)
        return !revisionOverflow && !generationOverflow && matchesScope(row) && row["revision"].integer == nextRevision &&
            Self.generation(row["authorization_generation"]) == nextGeneration
    }

    private func matchesScope(_ row: WatchValue) -> Bool {
        row["project_id"].string.opaqueID == ticket.project.opaqueID && row["session_id"].string.opaqueID == session
    }
}
