import ChecklistTransport
import Foundation

package struct FileProofSignInput: Sendable {
    package struct Target: Sendable {
        package let projectID: String
        package let taskID: String
        package let expectedTicketRevision: Int64
        package let kind: LocalReferenceKind
        package let url: URL

        package init(projectID: String, taskID: String, expectedTicketRevision: Int64, kind: LocalReferenceKind, url: URL) {
            self.projectID = projectID
            self.taskID = taskID
            self.expectedTicketRevision = expectedTicketRevision
            self.kind = kind
            self.url = url
        }
    }

    package struct Admission: Sendable {
        package let commandID: String
        package let token: String
        package let ttlSeconds: Int64

        package init(commandID: String, token: String, ttlSeconds: Int64 = 45) {
            (self.commandID, self.token, self.ttlSeconds) = (commandID, token, ttlSeconds)
        }
    }

    package let scope: InstallationScope
    package let target: Target
    package let binding: WorkspaceBinding
    package let admission: Admission
    package let context: (relink: ReferenceRelinkTarget?, request: ReferenceRequestContext?)

    package init(
        scope: InstallationScope, target: Target, binding: WorkspaceBinding,
        admission: Admission, context: (relink: ReferenceRelinkTarget?, request: ReferenceRequestContext?) = (nil, nil)
    ) {
        (self.scope, self.target, self.binding, self.admission, self.context) =
            (scope, target, binding, admission, context)
    }

    package func validate() throws {
        guard (1...SignedMachineProof.maxTTLSeconds).contains(admission.ttlSeconds) else {
            throw FileReferenceError.proofExpired
        }
        guard target.url.isFileURL, !target.url.path.isEmpty,
              !target.projectID.isEmpty, !target.taskID.isEmpty, target.expectedTicketRevision > 0,
              admission.commandID.isWireUUID, Self.isValidAdmission(admission.token) else {
            throw FileReferenceError.invalidProof
        }
        try validateContext()
    }

    private func validateContext() throws {
        if target.kind == .directory && context.request == nil {
            throw FileReferenceError.unsupportedKind
        }
        if let relink = context.relink, relink.attachmentID.isEmpty || relink.expectedRevision <= 0 {
            throw FileReferenceError.invalidProof
        }
        if let request = context.request {
            let valid = !request.requestID.isEmpty && !request.fileRequestID.isEmpty
                && request.expectedRevision > 0 && request.formRevision > 0
            if !valid { throw FileReferenceError.invalidProof }
        }
    }

    private static func isValidAdmission(_ value: String) -> Bool {
        guard value.hasPrefix("v1.") else { return false }
        return SignedMachineProof.isValidBase64URL(String(value.dropFirst(3)), exactBytes: 32)
    }

    func wirePayload() throws -> Data {
        try validate()
        guard let epoch = Int64(scope.authorityEpoch), epoch > 0,
              let ownerGen = Int64(scope.issuerGeneration), ownerGen > 0 else {
            throw FileReferenceError.invalidProof
        }
        var payload = baseWireFields(epoch: epoch, ownerGen: ownerGen)
        if let relink = context.relink {
            payload["relink"] = ["attachment_id": relink.attachmentID, "expected_revision": relink.expectedRevision]
        }
        if let request = context.request {
            payload["request"] = [
                "request_id": request.requestID, "expected_revision": request.expectedRevision,
                "form_revision": request.formRevision, "file_request_id": request.fileRequestID,
            ]
        }
        return try JSONSerialization.data(withJSONObject: payload, options: [.sortedKeys])
    }

    private func baseWireFields(epoch: Int64, ownerGen: Int64) -> [String: Any] {
        [
            "origin": scope.origin.description, "server_id": scope.serverID, "incarnation": scope.incarnation,
            "authority_epoch": epoch, "project_id": target.projectID, "task_id": target.taskID,
            "expected_ticket_revision": target.expectedTicketRevision, "workspace_revision": binding.revision,
            "root_ref": binding.rootRef, "root_fingerprint": binding.rootFingerprint,
            "owner_issuer_id": scope.issuer, "owner_generation": ownerGen,
            "machine_id": binding.machineID, "machine_generation": binding.machineGeneration,
            "machine_grant_generation": binding.machineGrantGeneration,
            "command_id": admission.commandID, "admission": admission.token,
            "ttl_secs": admission.ttlSeconds, "kind": target.kind.rawValue, "target_path": target.url.path,
        ]
    }
}

package protocol FileProofSigning: Sendable {
    func signReference(_ input: FileProofSignInput) async throws -> SignedMachineProof
}

package struct MacHostFileProofSigner: FileProofSigning {
    private let exchange: @Sendable (Data) throws -> Data
    private let now: @Sendable () -> Date

    package init(
        exchange: @escaping @Sendable (Data) throws -> Data = { try FileProofHostSocket.exchange($0) },
        now: @escaping @Sendable () -> Date = Date.init
    ) {
        (self.exchange, self.now) = (exchange, now)
    }

    package func signReference(_ input: FileProofSignInput) async throws -> SignedMachineProof {
        let frame = try input.wirePayload()
        let rawReply = try await Task.detached(priority: .userInitiated) { [exchange] in
            try exchange(frame)
        }.value
        let proof = try Self.decodeReply(rawReply)
        try proof.validate(against: input.binding, expectedKind: input.target.kind, now: now())
        return proof
    }

    static func decodeReply(_ data: Data) throws -> SignedMachineProof {
        let reply = try JSONDecoder().decode(SignerWireReply.self, from: data)
        if reply.status == "ok", let file = reply.file, let proof = reply.machineProof {
            return SignedMachineProof(file: file, machineProof: proof)
        }
        if reply.status == "err" {
            throw FileReferenceError.fromHostCode(reply.code ?? "SIGNING_FAILED")
        }
        throw FileReferenceError.invalidProof
    }
}

private struct SignerWireReply: Decodable {
    let status: String
    let file: ProofFileMetadata?
    let machineProof: MachineProofPayload?
    let code: String?

    enum CodingKeys: String, CodingKey {
        case status, file, machineProof = "machine_proof", code
    }
}
