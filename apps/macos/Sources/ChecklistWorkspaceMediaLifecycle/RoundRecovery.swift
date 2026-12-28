import ChecklistTransport
import Foundation

// Existing featureless reservations predate any round-specific draft. Their signed
// arguments identify the project, operation and part, never the round itself.
struct PendingRoundApply {
    let operation: String
    let chunk: String
    let command: String
    let inFlight: Bool

    init?(_ entry: (command: String, arguments: Data, inFlight: Bool), project: String) {
        guard let args = try? JSONDecoder().decode([String: String].self, from: entry.arguments),
              args["project_id"].opaqueID == project.opaqueID, entry.command.isWireUUID,
              let operation = args["operation_id"], operation.isWireUUID,
              let chunk = args["chunk_id"], chunk.isWireUUID else { return nil }
        self.operation = operation
        self.chunk = chunk
        command = entry.command
        inFlight = entry.inFlight
    }
}

extension RoundVisit {
    func pendingGroups() async throws -> [String: [PendingRoundApply]] {
        let entries = try await api.client.pendingMediaApplies(project: api.project)
        try await validate()
        let applies = entries.compactMap { PendingRoundApply($0, project: api.project) }
        return Dictionary(grouping: applies, by: \.operation)
    }

    // The shared draft remembers the displayed receipt. Reconcile other reservations
    // independently so one missing operation cannot prevent checks on a later one.
    func restoreGroups() async throws {
        let saved = try await savedOperation()
        let groups = try await pendingGroups()
        var ids = Set(groups.keys)
        if let saved { ids.insert(saved) }
        var selected: WatchValue?
        var unresolved: (any Error)?
        for id in ids.sorted() {
            do {
                guard let data = try await restoreOperation(id, applies: groups[id] ?? [], saved: saved == id)
                else { continue }
                try await reconcileReceipts(data.requireArray("chunk_results"), operationID: id)
                if selected == nil || saved == id { selected = data }
            } catch {
                try await checkRecoveryAccess(error)
                unresolved = error
            }
        }
        if let unresolved { pending = true; throw unresolved }
        if let selected { try presentGroup(selected) }
    }

    private func restoreOperation(_ id: String, applies: [PendingRoundApply], saved: Bool) async throws -> WatchValue? {
        let data: WatchValue
        do {
            data = try await projectOperation(id)
        } catch ClientError.refused(404, "NOT_FOUND") {
            let resolved = try await reconcileMissingOperation(applies)
            guard saved else { return nil }
            guard resolved else { throw WatchIssue.changed }
            try await dismissGroup(id)
            if operation?["id"] == .string(id) { operation = nil; receipt = [] }
            return nil
        } catch {
            try await checkRecoveryAccess(error)
            if saved { throw error }
            return nil
        }
        guard data["round_id"] == .string(round) else {
            if saved { throw WatchIssue.changed }
            return nil
        }
        return data
    }

    // A deleted operation cannot establish the outcome of a command. Only the exact
    // command receipt or a transport-verified absence can retire its journal entry.
    private func reconcileMissingOperation(_ applies: [PendingRoundApply]) async throws -> Bool {
        for apply in applies where !apply.inFlight {
            try await validate()
            do {
                _ = try await api.client.recoverReservedMediaChunk(
                    project: api.project, operation: apply.operation, chunk: apply.chunk,
                    commandID: apply.command, retiringAbsence: true)
            } catch {
                try await checkRecoveryAccess(error)
            }
        }
        let waiting = try await api.client.pendingCommandIDs(awaitingReceiptOnly: true)
        try await validate()
        return !applies.contains { waiting.contains($0.command) }
    }

    private func checkRecoveryAccess(_ error: any Error) async throws {
        guard !(error is CancellationError), WatchIssue(error) != .denied else { throw error }
        try await validate()
    }
}
