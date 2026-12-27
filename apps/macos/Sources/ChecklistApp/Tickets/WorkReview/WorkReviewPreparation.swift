import ChecklistOwner
import ChecklistTransport
import Foundation

extension WorkReviewRequest {
    package var canPrepareInstruction: Bool { gate != "human_approval" && state == "queued" }
}

extension WorkReviewRead {
    func preparationProviders(for request: WorkReviewRequest) async throws -> [String] {
        guard request.canPrepareInstruction else { throw ClientError.stale }
        let packet = try await reviewContext(request)
        let contract = try WorkReviewPreparation.contract(in: packet, request: request, ticket: ticket)
        return WorkReviewPreparation.providers(in: contract)
    }

    func prepareReview(
        _ request: WorkReviewRequest, provider: String, scope: InstallationScope
    ) async throws -> WorkReviewPreparation? {
        guard request.canPrepareInstruction, try await client.currentProjectScope(ticket.project) == scope else {
            throw ClientError.stale
        }
        let fields: [String: WatchValue] = [
            "project_id": .string(ticket.project), "task_id": .string(ticket.id),
            "review_request_id": .string(request.id.rawValue), "target_manifest_id": .string(request.manifest.rawValue),
            "gate": .string(request.gate), "expected_revision": .integer(request.revision), "provider": .string(provider),
        ]
        let body = try JSONEncoder().encode(fields)
        do {
            let packet = try await client.readReviewPreparation(project: ticket.project, body: body).decode(WatchValue.self)
            try Task.checkCancellation()
            guard try await client.currentProjectScope(ticket.project) == scope else { throw ClientError.stale }
            return try WorkReviewPreparation(packet, request: request, ticket: ticket, provider: provider)
        } catch let error as ClientError where error.isUnavailableProjection {
            return nil
        }
    }
}

package struct WorkReviewPreparation: Equatable, Sendable {
    let provider: String
    let instruction: String
    let contract: WatchValue

    init(_ packet: WatchValue, request: WorkReviewRequest, ticket: WatchID, provider: String) throws {
        let contract = try Self.contract(in: packet, request: request, ticket: ticket)
        guard packet["mode"].string == "copy_instruction", packet["provider"].string == provider,
              packet["launch_available"].bool == false, packet["session_connected"].bool == false,
              packet["claim_acquired"].bool == false, Self.providers(in: contract).contains(provider),
              let instruction = packet["instruction"].string, !instruction.workText.isEmpty else {
            throw ClientError.invalidResponse
        }
        self.provider = provider
        self.instruction = instruction
        self.contract = contract
    }

    static func contract(in packet: WatchValue, request: WorkReviewRequest, ticket: WatchID) throws -> WatchValue {
        let task = packet["task"]
        let contract = packet["review_contract"]
        guard let current = WorkReviewRequest(packet["review_request"], ticket: ticket, manifest: request.manifest.rawValue),
              current.id == request.id, current.gate == request.gate, current.revision == request.revision,
              current.canPrepareInstruction, task["id"].string.opaqueID == ticket.id.opaqueID,
              task["project_id"].string.opaqueID == ticket.project.opaqueID,
              task["current_manifest_id"].string.opaqueID == request.manifest,
              task["active_attempt_id"] == .null, task["active_verification_request_id"] == .null,
              packet["target_manifest"]["id"].string.opaqueID == request.manifest,
              contract["task_id"].string.opaqueID == ticket.id.opaqueID,
              contract["manifest_id"].string.opaqueID == request.manifest else { throw ClientError.stale }
        var fields = contract.fields
        let expected = fields.removeValue(forKey: "sha256")?.string
        let canonical = try CanonicalJSON.encode(JSONEncoder().encode(fields))
        guard canonical.ownerDigest == expected else { throw ClientError.integrity }
        return contract
    }

    package static func providers(in contract: WatchValue) -> [String] {
        let policy = contract["review_policy"]
        let allowed = policy["allowed_providers"].array.compactMap(\.string)
        let reviewers = policy["roles"]["reviewer"]["providers"].array.compactMap(\.string)
        return ["codex", "claude", "gemini"].filter { allowed.contains($0) && reviewers.contains($0) }
    }

    package static func providerTitle(_ provider: String) -> String {
        switch provider {
        case "codex": "Codex"
        case "gemini": "Gemini"
        default: "Claude"
        }
    }
}
