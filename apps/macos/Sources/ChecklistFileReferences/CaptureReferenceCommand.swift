import ChecklistOwner
import ChecklistTransport
import Foundation
import os

extension FileReferenceService {
    /// The feature is unique to one queue entry. The native journal retains the
    /// final signed arguments even when the first response never reaches the app.
    package struct Capture: Sendable {
        let spec: SaveSpec
        let feature: DraftScope
        let binding: WorkspaceBinding
        let scope: InstallationScope
        let checkFile: @Sendable (ProofFileMetadata) throws -> Void

        package init(target: FileProofSignInput.Target, feature: DraftScope, binding: WorkspaceBinding,
                     scope: InstallationScope, checkFile: @escaping @Sendable (ProofFileMetadata) throws -> Void) {
            self.spec = SaveSpec(target: target)
            self.feature = feature
            self.binding = binding
            self.scope = scope
            self.checkFile = checkFile
        }
    }

    package func saveCapture(
        _ capture: Capture, verifyTarget: @escaping @Sendable () async throws -> Void
    ) async throws -> OwnerResult {
        let target = capture.spec.target
        guard try await client.currentProjectScope(target.projectID) == capture.scope else { throw ClientError.stale }
        let accessed = target.url.startAccessingSecurityScopedResource()
        defer { if accessed { target.url.stopAccessingSecurityScopedResource() } }
        let recorded = try await client.featureCommand(for: capture.feature)
        let proof = OSAllocatedUnfairLock<SignedMachineProof?>(initialState: nil)
        let verify: @Sendable () async throws -> Void = {
            try Task.checkCancellation()
            try await verifyTarget()
            guard try await client.currentProjectScope(target.projectID) == capture.scope else { throw ClientError.stale }
            if let signed = proof.withLock({ $0 }) {
                try signed.validate(against: capture.binding, expectedKind: target.kind, now: now())
                try capture.checkFile(signed.file)
            }
        }
        let receipt: CommandReceipt
        if let recorded {
            let signed = try JSONDecoder().decode(SignedMachineProof.self, from: recorded.arguments)
            try capture.checkFile(signed.file)
            proof.withLock { $0 = signed }
            let intent = try Self.finalIntent(spec: capture.spec, binding: capture.binding, proof: signed)
            // Look up a receipt before checking freshness. A committed link must
            // remain recoverable after its proof expires or the file moves.
            guard recorded.arguments == intent.arguments else { throw ClientError.stale }
            receipt = try await resumeCapture(recorded.id, intent: intent, signed: signed, verify: verify)
        } else {
            let binder = admissionBinder(spec: capture.spec, binding: capture.binding, scope: capture.scope, captured: proof)
            let intent = try Self.placeholderIntent(spec: capture.spec, binding: capture.binding)
            receipt = try await ChecklistClient.$bindAdmission.withValue(binder) {
                try await client.sendOwnerCommand(intent, feature: .init(scope: capture.feature), verifyTarget: verify)
            }
        }
        let result = try await OwnerResult.observe(receipt, feature: capture.feature, using: client)
        if case let .committed(_, data) = result {
            guard let signed = proof.withLock({ $0 }) else { throw FileReferenceError.invalidProof }
            _ = try Self.validateCommitted(data, spec: capture.spec, binding: capture.binding, proof: signed)
        }
        return result
    }

    private func resumeCapture(
        _ id: String, intent: OwnerIntent, signed: SignedMachineProof,
        verify: @escaping @Sendable () async throws -> Void
    ) async throws -> CommandReceipt {
        if signed.machineProof.expiresAt <= Int64(now().timeIntervalSince1970) {
            return try await recoverOrRetire(id, failure: FileReferenceError.proofExpired)
        }
        do {
            return try await client.retryOwnerCommand(id, matching: intent, verifyTarget: verify)
        } catch ClientError.stale {
            return try await recoverOrRetire(id, failure: ClientError.stale)
        } catch let failure as FileReferenceError {
            return try await recoverOrRetire(id, failure: failure)
        }
    }

    private func recoverOrRetire(_ id: String, failure: any Error) async throws -> CommandReceipt {
        // Only a verified NOT_FOUND with no request in flight retires this
        // admission. Leave the selection queued for another explicit press.
        guard let receipt = try await client.recoverCommand(id, retiringAbsence: true) else { throw failure }
        return receipt
    }
}
