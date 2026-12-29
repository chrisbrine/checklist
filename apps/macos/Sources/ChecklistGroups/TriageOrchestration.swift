import ChecklistTransport
import Foundation

package enum TriageNativeAction: String, Identifiable, Sendable {
    case start, checkpoint, resume, takeover

    package var id: Self { self }
    package var title: String {
        switch self {
        case .start: "Start orchestration"
        case .checkpoint: "Save orchestration checkpoint"
        case .resume: "Resume orchestration"
        case .takeover: "Take over orchestration"
        }
    }

    package var requiresReason: Bool { self == .resume || self == .takeover }
}

package enum TriageOrchestration: Equatable, Sendable {
    case plan
    case current(TriageOrchestratorBinding)
    case recoveryRequired(TriageOrchestratorBinding)
    case finished

    package init?(_ group: GroupRecord) {
        guard group.kind == .triage else { return nil }
        let row = group.value
        if row["plan"].bool == true, row["orchestrator"] == .null, !group.orchestrated {
            self = group.archived && row["orchestration"]["state"].string == "finished" ? .finished : .plan
            return
        }
        guard row["plan"].bool == false, group.orchestrated,
              let binding = TriageOrchestratorBinding(row) else { return nil }
        switch row["orchestration_connection"].string {
        case "current": self = .current(binding)
        case "recovery_required": self = .recoveryRequired(binding)
        default: return nil
        }
    }

    package var actions: [TriageNativeAction] {
        switch self {
        case .plan: [.start]
        case .current: [.checkpoint, .takeover]
        case .recoveryRequired: [.resume, .takeover]
        case .finished: []
        }
    }

    package var stateLabel: String {
        switch self {
        case .plan: "Plan"
        case .current: "Orchestrating"
        case .recoveryRequired: "Recovery required"
        case .finished: "Finished"
        }
    }

    package var binding: TriageOrchestratorBinding? {
        switch self {
        case .plan, .finished: nil
        case .current(let binding), .recoveryRequired(let binding): binding
        }
    }
}

package struct TriageOrchestratorBinding: Equatable, Sendable {
    package let orchestration: OpaqueID
    package let session: OpaqueID
    package let provider: String
    package let generation: String

    package init?(_ row: WatchValue) {
        let active = row["orchestration"]
        let actor = row["orchestrator"]
        guard let session = active["session_id"].string, !session.isEmpty,
              let id = active["id"].string, !id.isEmpty,
              actor["session_id"].string.opaqueID == session.opaqueID,
              actor["orchestration_id"].string.opaqueID == id.opaqueID,
              let provider = active["provider"].string, ["codex", "claude", "gemini"].contains(provider),
              actor["provider"].string == provider,
              let generation = active["session_authorization_generation"].string,
              let number = Int64(generation), number > 0, String(number) == generation else { return nil }
        self.orchestration = id.opaqueID
        self.session = session.opaqueID
        self.provider = provider
        self.generation = generation
    }
}

package struct TriageNativeRequest: Identifiable, Sendable {
    package let id: WatchID
    package let revision: Int64
    package let orchestration: TriageOrchestration
    package let action: TriageNativeAction

    package init(_ group: GroupRecord, action: TriageNativeAction) throws {
        guard !group.archived, let orchestration = TriageOrchestration(group), orchestration.actions.contains(action) else {
            throw ClientError.invalidRequest
        }
        id = group.id
        revision = group.revision
        self.orchestration = orchestration
        self.action = action
    }

    package func prepare(using gateway: GroupGateway, scope: InstallationScope, text: String) async throws -> String? {
        let arguments = try arguments(text)
        guard gateway.project.opaqueID == id.project.opaqueID,
              try await gateway.client.currentProjectScope(id.project) == scope else { throw ClientError.stale }
        do {
            let fresh = try await gateway.group(.triage, id.id)
            guard !fresh.archived, revision == fresh.revision, orchestration == TriageOrchestration(fresh),
                  try await gateway.client.currentProjectScope(id.project) == scope else { throw ClientError.stale }
            return try instruction(arguments, origin: scope.origin)
        } catch let error as ClientError where error.isUnavailableProjection {
            return nil
        }
    }

    package func arguments(_ text: String) throws -> [String: WatchValue] {
        let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard text.utf8.count <= 4000, !action.requiresReason || !text.isEmpty else { throw ClientError.invalidRequest }
        var fields: [String: WatchValue] = ["project_id": .string(id.project), "triage_id": .string(id.id),
                                           "expected_revision": .integer(revision), "action": .string(action.rawValue)]
        if !text.isEmpty { fields[action.requiresReason ? "reason" : "progress"] = .string(text) }
        return fields
    }

    private func instruction(_ arguments: [String: WatchValue], origin: ServerOrigin) throws -> String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        let selectors = try encoder.encode(arguments)
        return """
            Use the Checklist installation at \(origin.description).
            \(try callerInstruction(encoder))
            Verify the active enrollment and coordinator eligibility for this exact `project_id`. Omit `command_id` on a fresh MCP write so the broker obtains a server-issued ID, then call the Checklist MCP tool `triage_orchestrate` with these arguments. If a reply is lost, check `command_status` for this exact `project_id` and reuse the original `command_id` only with these identical arguments. Orchestration binds no folder and acquires no ticket claims (`work_claim` stays per ticket). Report its receipt:
            \(String(decoding: selectors, as: UTF8.self))
            """
    }

    private func callerInstruction(_ encoder: JSONEncoder) throws -> String {
        guard let binding = orchestration.binding else {
            return "Run this from an eligible enrolled Codex, Claude or Gemini conversation."
        }
        let session = try encoder.encode(binding.session.rawValue)
        let reference = "\(binding.provider) session \(String(decoding: session, as: UTF8.self))"
        switch action {
        case .start: return "Run this from an eligible enrolled Codex, Claude or Gemini conversation."
        case .takeover: return "Run this from a different eligible enrolled Codex, Claude or Gemini conversation than \(reference)."
        case .checkpoint: return "Run this from the exact current \(reference) at authorization generation \(binding.generation)."
        case .resume:
            return "Run this from the same verified native conversation as \(reference), after its compatible reenrollment. Check that `service_info` reports resume available for this Triage."
        }
    }
}
