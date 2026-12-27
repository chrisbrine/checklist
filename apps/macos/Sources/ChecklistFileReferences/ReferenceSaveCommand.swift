import ChecklistOwner
import ChecklistTransport
import Foundation
import os

/// Sends owner-signed `attachment_reference_save` commands (new or relink) by binding
/// a freshly-minted server command admission to a `<= 60s` machine-host file proof.
package struct FileReferenceService: Sendable {
    package static let saveMethod = "attachment_reference_save"

    package let client: ChecklistClient
    package let signer: any FileProofSigning
    package let now: @Sendable () -> Date

    package init(
        client: ChecklistClient,
        signer: any FileProofSigning = MacHostFileProofSigner(),
        now: @escaping @Sendable () -> Date = Date.init
    ) {
        (self.client, self.signer, self.now) = (client, signer, now)
    }

    package struct SaveSpec: Sendable {
        package let target: FileProofSignInput.Target
        package let request: ReferenceRequestContext?
        package let relink: ReferenceRelinkTarget?
        package let ttlSeconds: Int64

        package init(
            target: FileProofSignInput.Target, request: ReferenceRequestContext? = nil,
            relink: ReferenceRelinkTarget? = nil, ttlSeconds: Int64 = 45
        ) {
            (self.target, self.request, self.relink, self.ttlSeconds) = (target, request, relink, ttlSeconds)
        }
    }

    package func save(
        _ spec: SaveSpec,
        verifyTarget: @escaping @Sendable () async throws -> Void
    ) async throws -> SavedLocalReference {
        let accessed = spec.target.url.startAccessingSecurityScopedResource()
        defer { if accessed { spec.target.url.stopAccessingSecurityScopedResource() } }
        let project = spec.target.projectID
        let binding = try await WorkspaceBinding.read(project: project, using: client)
        let scope = try await client.currentProjectScope(project)
        let captured = OSAllocatedUnfairLock<SignedMachineProof?>(initialState: nil)
        let binder = admissionBinder(spec: spec, binding: binding, scope: scope, captured: captured)
        let receipt = try await ChecklistClient.$bindAdmission.withValue(binder) {
            try await client.sendOwnerCommand(try Self.placeholderIntent(spec: spec, binding: binding)) {
                try await verifyTarget()
                guard try await client.currentProjectScope(project) == scope else { throw ClientError.stale }
            }
        }
        return try await decodeSaved(receipt: receipt, spec: spec, binding: binding, proof: captured.withLock { $0 })
    }

    package func relink(
        _ spec: SaveSpec,
        verifyTarget: @escaping @Sendable () async throws -> Void
    ) async throws -> SavedLocalReference {
        guard spec.relink != nil else { throw FileReferenceError.invalidProof }
        return try await save(spec, verifyTarget: verifyTarget)
    }

    private func admissionBinder(
        spec: SaveSpec, binding: WorkspaceBinding, scope: InstallationScope,
        captured: OSAllocatedUnfairLock<SignedMachineProof?>
    ) -> @Sendable (OwnerIntent, String, String, InstallationScope) async throws -> OwnerIntent {
        { _, commandID, admission, admittedScope in
            guard admittedScope == scope else { throw ClientError.stale }
            let input = FileProofSignInput(
                scope: admittedScope, target: spec.target, binding: binding,
                admission: .init(commandID: commandID, token: admission, ttlSeconds: spec.ttlSeconds),
                context: (relink: spec.relink, request: spec.request)
            )
            let proof = try await signer.signReference(input)
            try proof.validate(against: binding, expectedKind: spec.target.kind, now: now())
            captured.withLock { $0 = proof }
            return try Self.finalIntent(spec: spec, binding: binding, proof: proof)
        }
    }

    private func decodeSaved(
        receipt: CommandReceipt, spec: SaveSpec, binding: WorkspaceBinding, proof: SignedMachineProof?
    ) async throws -> SavedLocalReference {
        let observed = try await OwnerResult.observe(receipt, feature: nil, using: client)
        guard case .committed(_, let data) = observed else { throw ClientError.outcomeUnknown(receipt.id) }
        guard let proof else { throw FileReferenceError.invalidProof }
        return try Self.validateCommitted(data, spec: spec, binding: binding, proof: proof)
    }

    static func validateCommitted(
        _ data: WatchValue, spec: SaveSpec, binding: WorkspaceBinding, proof: SignedMachineProof
    ) throws -> SavedLocalReference {
        let attachmentID = try data.requiredText("id")
        let revision = try data.requiredRevision("revision")
        guard matchesCommittedMetadata(data, spec: spec, binding: binding, proof: proof) else {
            throw WatchIssue.changed
        }
        if let relink = spec.relink {
            guard attachmentID.opaqueID == relink.attachmentID.opaqueID,
                  revision == relink.expectedRevision + 1 else {
                throw FileReferenceError.revisionConflict
            }
        }
        return SavedLocalReference(
            attachmentID: attachmentID, revision: revision, workspaceRevision: binding.revision, file: proof.file
        )
    }

    private static func matchesCommittedMetadata(
        _ data: WatchValue, spec: SaveSpec, binding: WorkspaceBinding, proof: SignedMachineProof
    ) -> Bool {
        let expectedKind = LocalReferenceKind(rawValue: data["kind"].string ?? "")
        return data["mode"].string == "external_reference"
            && data["project_id"].string.opaqueID == spec.target.projectID.opaqueID
            && data["task_id"].string.opaqueID == spec.target.taskID.opaqueID
            && data["size"].integer == proof.file.size
            && data["workspace_revision"].integer == binding.revision
            && data["machine_id"].string.opaqueID == binding.machineID.opaqueID
            && data["root_ref"].string.opaqueID == binding.rootRef.opaqueID
            && data["sha256"].string == proof.file.sha256
            && data["name"].string == proof.file.name
            && data["local_ref"].string.opaqueID == proof.file.localRef.opaqueID
            && expectedKind == spec.target.kind
            && SignedMachineProof.isCleanBasename(proof.file.name)
    }

    private static func subject(spec: SaveSpec) -> String {
        if let relink = spec.relink { return "relink:\(relink.attachmentID):\(relink.expectedRevision)" }
        if let request = spec.request { return "req:\(request.requestID):\(request.formRevision):\(request.fileRequestID)" }
        return "task:\(spec.target.taskID)"
    }

    private static func placeholderIntent(spec: SaveSpec, binding: WorkspaceBinding) throws -> OwnerIntent {
        try encodeIntent(spec: spec, fields: [
            "project_id": .string(spec.target.projectID),
            "task_id": .string(spec.target.taskID),
            "expected_ticket_revision": .integer(spec.target.expectedTicketRevision),
            "workspace_revision": .integer(binding.revision),
        ])
    }

    static func finalIntent(
        spec: SaveSpec, binding: WorkspaceBinding, proof: SignedMachineProof
    ) throws -> OwnerIntent {
        var body: [String: WatchValue] = [
            "project_id": .string(spec.target.projectID),
            "task_id": .string(spec.target.taskID),
            "expected_ticket_revision": .integer(spec.target.expectedTicketRevision),
            "workspace_revision": .integer(binding.revision),
            "file": wireFile(proof.file),
            "machine_proof": wireProof(proof.machineProof),
        ]
        if let relink = spec.relink {
            body["attachment_id"] = .string(relink.attachmentID)
            body["expected_revision"] = .integer(relink.expectedRevision)
        }
        if let request = spec.request {
            body["request"] = .object([
                "request_id": .string(request.requestID), "expected_revision": .integer(request.expectedRevision),
                "form_revision": .integer(request.formRevision), "file_request_id": .string(request.fileRequestID),
            ])
        }
        return try encodeIntent(spec: spec, fields: body)
    }

    private static func wireFile(_ file: ProofFileMetadata) -> WatchValue {
        .object([
            "local_ref": .string(file.localRef), "kind": .string(file.kind.rawValue),
            "name": .string(file.name), "size": .integer(file.size), "sha256": .string(file.sha256),
        ])
    }

    private static func wireProof(_ proof: MachineProofPayload) -> WatchValue {
        .object([
            "machine_id": .string(proof.machineID), "machine_generation": .integer(proof.machineGeneration),
            "machine_grant_generation": .integer(proof.machineGrantGeneration),
            "expires_at": .integer(proof.expiresAt), "signature": .string(proof.signature),
        ])
    }

    private static func encodeIntent(spec: SaveSpec, fields: [String: WatchValue]) throws -> OwnerIntent {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        let form = "\(saveMethod):\(subject(spec: spec))"
        return try OwnerIntent(
            method: saveMethod,
            target: DraftScope(projectID: spec.target.projectID, form: form),
            arguments: encoder.encode(fields),
            bodyFields: .init(projectID: true)
        )
    }
}
