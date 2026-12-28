import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation

/// Both upload commands carry this tag in their own journal record from
/// admission onward. No preview, current round or Finder URL is needed to
/// find their receipts again after cancellation or a process restart.
@MainActor
enum IntakeUploads {
    private static let prefix = Data("shared-intake-upload-v1:".utf8)
    private static var active = Set<Data>()

    static func begin() -> Data {
        let tag = prefix + Data(UUID().uuidString.utf8)
        active.insert(tag)
        return tag
    }

    static func finish(_ tag: Data) { active.remove(tag) }

    static func owns(_ tag: Data) -> Bool {
        tag.starts(with: prefix) && !active.contains(tag)
    }
}

extension IntakeVisit {
    func interruptedUploads() async throws -> [DraftScope: String] {
        let client = api.client
        var found: [DraftScope: String] = [:]
        for id in try await client.pendingCommandIDs(includeSettledFeatures: true) {
            guard let command = try? await client.pendingFeature(for: id),
                  command.scope.projectID.opaqueID == api.project.opaqueID,
                  Self.uploadMethod(command.method, target: command.scope),
                  let stored = try await client.featureCommand(for: command.scope),
                  stored.id.opaqueID == id.opaqueID, let tag = stored.content, IntakeUploads.owns(tag) else { continue }
            found[command.scope] = id
        }
        try await validate()
        return found
    }

    private static func uploadMethod(_ method: String, target: DraftScope) -> Bool {
        switch method {
        case "upload_reserve": target.form.hasPrefix("shared-intake-reserve:")
        case "upload_commit": target.form.hasPrefix("intake-commit:")
        default: false
        }
    }

    func reconcileUploads() async throws -> AdminSnapshot {
        try await validate()
        guard !interrupted.isEmpty else { throw WatchIssue.changed }
        let exact = try await interruptedUploads()
        for (target, id) in interrupted where exact[target]?.opaqueID == id.opaqueID {
            try await reconcileUpload(target: target, id: id)
        }
        if try await hasPending(includeUploads: true) { return try waiting("Some upload results are still unconfirmed.") }
        try await home()
        return try show(.ready, "Checked the interrupted upload. Choose files again to start a new preview.")
    }

    private func reconcileUpload(target: DraftScope, id: String) async throws {
        try await validate()
        let client = api.client
        guard try await client.featureCommand(for: feature) == nil,
              try await client.featureCommand(for: target)?.id.opaqueID == id.opaqueID else { throw WatchIssue.changed }
        let outstanding = try await client.pendingCommandIDs(awaitingReceiptOnly: true)
        if outstanding.contains(where: { $0.opaqueID == id.opaqueID }) {
            try await validate()
            guard let receipt = try await client.recoverCommand(id, retiringAbsence: true), receipt.terminal else { return }
        }
        try await validate()
        try await client.retireFeature(target, commandID: id)
    }
}
