import ChecklistTransport
import Observation
import SwiftUI

@MainActor @Observable
final class StorageAction {
    var confirmation: Confirmation?
    private(set) var result: StorageResult?
    private(set) var pendingCommand: String?
    private(set) var message: String?
    private(set) var busy = false
    private(set) var target: DraftScope?
    private(set) var confirmedScope: InstallationScope?
    private(set) var previousCommand = false
    private(set) var canRetry = false
    private var original: StorageIntent?

    struct Confirmation {
        let title: String
        let detail: String
        let target: StorageIntent
    }

    func ask(_ title: String, _ detail: String, _ make: () throws -> StorageIntent) {
        guard !busy, pendingCommand == nil else { return }
        do { confirmation = .init(title: title, detail: detail, target: try make()) }
        catch { message = storageError(error) }
    }

    func submit(_ confirmation: Confirmation, using client: StorageClient) async {
        await submitReviewed(using: client) { confirmation.target }
    }

    func submitReviewed(using client: StorageClient, _ make: () throws -> StorageIntent) async {
        guard !busy, pendingCommand == nil else { return }
        do {
            let intent = try make()
            target = intent.intent.target
            original = intent
            confirmedScope = nil
            previousCommand = false
            await run(using: client) {
                confirmedScope = try await client.scope(project: intent.intent.target.projectID)
                return try await client.confirm(intent)
            }
        } catch { message = storageError(error) }
    }

    func check(using client: StorageClient) async {
        guard let pendingCommand else { return }
        await run(using: client) { try await client.client.recoverCommand(pendingCommand) }
    }

    func retry(using client: StorageClient) async {
        guard canRetry, !previousCommand, let original, let id = pendingCommand else { return }
        await run(using: client) {
            try await client.client.retryOwnerCommand(id, matching: original.intent) {
                try await original.verify(using: client)
            }
        }
    }

    private func run(using client: StorageClient, _ work: () async throws -> CommandReceipt?) async {
        guard !busy else { return }
        busy = true
        canRetry = false
        result = nil
        message = nil
        defer { busy = false }
        do {
            let receipt = try await work().map(StorageResult.init)
            if let receipt {
                try await record(receipt, using: client)
            } else {
                canRetry = !previousCommand && original != nil
                message = canRetry ? "The server has no receipt. You can retry the original change." :
                    "The server has no receipt for the previous change. Reopen this pane with the original values to retry it."
            }
        } catch ClientError.outcomeUnknown(let id) {
            pendingCommand = id
            message = previousCommand ? "The previous change is still unresolved." : "The outcome is unknown. Check the original command."
        } catch let prior as PriorStorageCommand {
            pendingCommand = prior.id
            previousCommand = true
            message = "A previous change has a different confirmation. Check its receipt before confirming this change again."
        } catch let error as ClientError where error.isUnavailableProjection {
            message = nil
        } catch {
            message = storageError(error)
        }
    }

    private func record(_ receipt: StorageResult, using client: StorageClient) async throws {
        if !previousCommand, receipt.succeeded {
            try await verifySuccess(receipt, using: client)
        }
        result = previousCommand ? nil : receipt
        pendingCommand = receipt.pending ? receipt.command : nil
        message = previousCommand ? "Previous change: \(receipt.statusText)" : receipt.statusText
        if !receipt.pending, let target {
            try await client.client.retireFeature(target, commandID: receipt.command)
        }
    }

    private func verifySuccess(_ receipt: StorageResult, using client: StorageClient) async throws {
        if target?.form == "backup_create" {
            pendingCommand = receipt.command
            try await client.verifyBackupReceipt(receipt)
        }
        if let expected = original?.check?.receipt {
            pendingCommand = receipt.command
            guard expected.matches(receipt.data) else { throw ClientError.integrity }
        }
    }
}

func storageError(_ error: Error) -> String {
    switch error {
    case is CancellationError: "Canceled."
    case ClientError.stale: "The confirmed information changed. Reload and review it again."
    case ClientError.revoked: "Access was revoked."
    case ClientError.offline: "The server is unreachable."
    case ClientError.ownerProofRefused(let code): code.map { "Owner confirmation refused (\($0))." } ?? "Owner confirmation refused."
    case ClientError.refused(let status, let code): code.map { "The server refused the request (\($0))." } ?? "Request refused (HTTP \(status))."
    default: "Checklist could not verify the response."
    }
}

struct StorageActionStatus: View {
    let action: StorageAction
    let client: StorageClient

    var body: some View {
        if action.busy { ProgressView().controlSize(.small) }
        if let message = action.message { Text(message).accessibilityLiveRegionCompat() }
        if let id = action.result?.operation ?? action.result?.command ?? action.pendingCommand {
            LabeledContent("Receipt", value: id).textSelection(.enabled)
        }
        if action.pendingCommand != nil {
            Button("Check operation") { Task { await action.check(using: client) } }
                .disabled(action.busy)
        }
        if action.canRetry {
            Button("Retry original change") { Task { await action.retry(using: client) } }.disabled(action.busy)
        }
    }
}

extension View {
    func storageConfirmation(_ action: StorageAction, client: StorageClient) -> some View {
        let selected = action.confirmation
        return confirmationDialog(selected?.title ?? "Confirm change", isPresented: Binding(
            get: { action.confirmation != nil },
            set: { if !$0 { action.confirmation = nil } }
        ), presenting: selected) { command in
            Button("Confirm") { Task { await action.submit(command, using: client) } }
            Button("Cancel", role: .cancel) {}
        } message: { command in
            Text(command.detail)
        }
    }

    fileprivate func accessibilityLiveRegionCompat() -> some View {
        accessibilityAddTraits(.updatesFrequently)
    }
}
