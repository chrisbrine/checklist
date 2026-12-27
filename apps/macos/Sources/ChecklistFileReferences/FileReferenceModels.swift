import ChecklistTransport
import Foundation

package enum FileSelectionMode: String, Codable, Equatable, Sendable {
    case copy
    case localReference = "local_reference"
}

package enum LocalReferenceKind: String, Codable, Equatable, Sendable {
    case file
    case directory
}

package enum FileReferenceError: Error, Equatable, Hashable, Sendable {
    case workspaceNotBound, machineHostUnavailable, outsideWorkspace, symlinkEscape
    case workspaceRootMismatch, fileChanged, fileMissing, unsupportedKind
    case fileTooLarge, proofExpired, revisionConflict, mixedFileKinds
    case directoryRequiresLocalReference, invalidProof
    case hostRefused(String)

    private static let messages: [Self: String] = [
        .workspaceNotBound: "This project has no bound folder on this Mac. Bind a folder in Project Settings first.",
        .machineHostUnavailable: "Checklist could not reach the Mac host to verify this file. Check that the Checklist helper is running.",
        .outsideWorkspace: "Choose a file or folder inside this project’s bound folder on this Mac.",
        .symlinkEscape: "Symbolic links cannot be kept as local workspace references. Choose the real file or folder inside the bound workspace.",
        .workspaceRootMismatch: "The bound workspace folder on this Mac changed. Rebind it in Project Settings and try again.",
        .fileChanged: "The chosen file or folder changed while Checklist was checking it. Try again.",
        .fileMissing: "That file or folder could not be found inside this project’s workspace.",
        .unsupportedKind: "Choose a regular file or folder that matches what this question asks for.",
        .fileTooLarge: "This file or folder is larger than Checklist can verify as a local reference.",
        .proofExpired: "The verification proof expired before it was sent. Choose the file again.",
        .revisionConflict: "This file reference changed on the server. Refresh and try relinking again.",
        .mixedFileKinds: "One question takes either uploaded copies or files kept on this Mac, not both.",
        .directoryRequiresLocalReference: "Folders stay on this Mac and cannot be sent as an uploaded copy.",
    ]

    private static let codes: [String: Self] = [
        "FILE_OUTSIDE_WORKSPACE": .outsideWorkspace,
        "SYMLINK_ESCAPE_REFUSED": .symlinkEscape,
        "WORKSPACE_ROOT_MISMATCH": .workspaceRootMismatch,
        "FILE_CHANGED": .fileChanged,
        "FILE_MISSING": .fileMissing,
        "UNSUPPORTED_FILE_KIND": .unsupportedKind,
        "FILE_TOO_LARGE": .fileTooLarge,
        "PROOF_EXPIRED": .proofExpired,
        "REVISION_CONFLICT": .revisionConflict,
    ]

    /// Plain-English message with zero host paths, IDs, digests, or secrets.
    package var userMessage: String {
        Self.messages[self] ?? "Checklist could not verify this local reference. Choose the file again."
    }

    package static func fromHostCode(_ code: String) -> Self {
        codes[code] ?? .hostRefused(code)
    }
}

package struct ReferenceRequestContext: Codable, Equatable, Sendable {
    package let requestID: String
    package let expectedRevision: Int64
    package let formRevision: Int64
    package let fileRequestID: String

    package init(requestID: String, expectedRevision: Int64, formRevision: Int64, fileRequestID: String) {
        (self.requestID, self.expectedRevision, self.formRevision, self.fileRequestID) =
            (requestID, expectedRevision, formRevision, fileRequestID)
    }
}

package struct ReferenceRelinkTarget: Codable, Equatable, Sendable {
    package let attachmentID: String
    package let expectedRevision: Int64

    package init(attachmentID: String, expectedRevision: Int64) {
        (self.attachmentID, self.expectedRevision) = (attachmentID, expectedRevision)
    }
}

package struct ProofFileMetadata: Codable, Equatable, Hashable, Sendable {
    package let localRef: String
    package let kind: LocalReferenceKind
    package let name: String
    package let size: Int64
    package let sha256: String

    enum CodingKeys: String, CodingKey {
        case localRef = "local_ref", kind, name, size, sha256
    }

    package init(localRef: String, kind: LocalReferenceKind, name: String, size: Int64, sha256: String) {
        (self.localRef, self.kind, self.name, self.size, self.sha256) = (localRef, kind, name, size, sha256)
    }
}

/// Verified server-committed local file or folder reference.
/// Intentionally stores NO local filesystem path so zero host path can reach drafts, pages, or logs.
package struct SavedLocalReference: Codable, Equatable, Hashable, Sendable {
    package let attachmentID: String
    package let revision: Int64
    package let sha256: String
    package let name: String
    package let size: Int64
    package let kind: LocalReferenceKind
    package let workspaceRevision: Int64
    package let localRef: String

    package init(attachmentID: String, revision: Int64, workspaceRevision: Int64, file: ProofFileMetadata) {
        self.attachmentID = attachmentID
        self.revision = revision
        self.sha256 = file.sha256
        self.name = file.name
        self.size = file.size
        self.kind = file.kind
        self.workspaceRevision = workspaceRevision
        self.localRef = file.localRef
    }

    package var wire: WatchValue {
        .object([
            "attachment_id": .string(attachmentID),
            "revision": .integer(revision),
            "sha256": .string(sha256),
        ])
    }
}

package struct MachineProofPayload: Codable, Equatable, Sendable {
    package let machineID: String
    package let machineGeneration: Int64
    package let machineGrantGeneration: Int64
    package let expiresAt: Int64
    package let signature: String

    enum CodingKeys: String, CodingKey {
        case machineID = "machine_id", machineGeneration = "machine_generation"
        case machineGrantGeneration = "machine_grant_generation", expiresAt = "expires_at", signature
    }

    package init(machine: WorkspaceBinding.Machine, expiresAt: Int64, signature: String) {
        self.machineID = machine.id
        self.machineGeneration = machine.generation
        self.machineGrantGeneration = machine.grantGeneration
        self.expiresAt = expiresAt
        self.signature = signature
    }
}

package struct SignedMachineProof: Codable, Equatable, Sendable {
    package static let maxTTLSeconds: Int64 = 60
    package let file: ProofFileMetadata
    package let machineProof: MachineProofPayload

    enum CodingKeys: String, CodingKey {
        case file, machineProof = "machine_proof"
    }

    package init(file: ProofFileMetadata, machineProof: MachineProofPayload) {
        (self.file, self.machineProof) = (file, machineProof)
    }

    package func validate(against binding: WorkspaceBinding, expectedKind: LocalReferenceKind, now: Date) throws {
        guard matchesBinding(binding) else { throw FileReferenceError.invalidProof }
        let remaining = machineProof.expiresAt - Int64(floor(now.timeIntervalSince1970))
        guard (1...Self.maxTTLSeconds).contains(remaining) else { throw FileReferenceError.proofExpired }
        guard isValidFile(expectedKind: expectedKind),
              Self.isValidBase64URL(machineProof.signature, exactBytes: 64) else {
            throw FileReferenceError.invalidProof
        }
    }

    private func matchesBinding(_ binding: WorkspaceBinding) -> Bool {
        machineProof.machineID.opaqueID == binding.machineID.opaqueID
            && machineProof.machineGeneration == binding.machineGeneration
            && machineProof.machineGrantGeneration == binding.machineGrantGeneration
    }

    private func isValidFile(expectedKind: LocalReferenceKind) -> Bool {
        file.kind == expectedKind && file.localRef.isWireUUID && file.sha256.isDigest
            && (0...9_007_199_254_740_991).contains(file.size) && Self.isCleanBasename(file.name)
    }

    package static func isCleanBasename(_ name: String) -> Bool {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, name != ".", name != "..", name.utf8.count <= 200 else { return false }
        return !name.unicodeScalars.contains { scalar in
            scalar == "/" || scalar == "\\" || CharacterSet.controlCharacters.contains(scalar)
        }
    }

    package static func isValidBase64URL(_ text: String, exactBytes: Int) -> Bool {
        let standard = text.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        let pad = (4 - standard.utf8.count % 4) % 4
        guard let decoded = Data(base64Encoded: standard + String(repeating: "=", count: pad)),
              decoded.count == exactBytes else { return false }
        let roundTrip = decoded.base64EncodedString()
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
        return roundTrip == text
    }
}
