import Foundation

enum CutoverBackup {
    static let intent = OwnerIntent(method: "backup_create", target: .init(projectID: nil, form: "cutover-backup"),
                                    arguments: Data(#"{"reason":"First verified backup after cutover"}"#.utf8))
}

struct CutoverBackupReport: Encodable, Sendable {
    let command_id: String
    let command_outcome: String
    var operation_id: String?
    var backup_id: String?
    var manifest_sha256: String?
    var verified_at: String?
    var backup_keep_count: Int?
}

private struct CutoverBackupGeneration: Decodable {
    let backup_id: String
    let status: String
    let format: String
    let manifest_sha256: String
    let verified_at: String

    func verificationTime(id: String) throws -> Date {
        guard backup_id == id, status == "complete", format == "checklist-store-snapshot",
              manifest_sha256.isDigest
        else { throw ClientError.invalidResponse }
        return try Date.ISO8601FormatStyle(includingFractionalSeconds: verified_at.contains(".")).parse(verified_at)
    }
}

private struct CutoverBackupRetention: Decodable {
    let backup_keep_count: Int
}

extension HTTPReply {
    func isAuthoritative(_ status: Int, _ code: String) -> Bool {
        response.statusCode == status && noStore && response.mimeType == "application/json" && refusalCode == code && (try? CanonicalJSON.validate(body)) != nil
    }
    var isAuthoritativeCommandAbsence: Bool { isAuthoritative(404, "NOT_FOUND") }
}

extension ChecklistClient {
    func captureCutoverBackup(project: String, rejectedOperation: String? = nil) async throws -> CutoverBackupReport {
        // The command is store-wide. The moved project is read separately as a cutover gate.
        let intent = CutoverBackup.intent
        do {
            if let rejectedOperation {
                let receipt = try await retryRejectedCutoverBackup(intent, project: project, operation: rejectedOperation)
                return try await reportCutoverBackup(receipt)
            }
            let receipt: CommandReceipt
            let previous = try featureCommand(for: intent.target)
            if let previous, let recovered = try await recoverCommand(previous.id) {
                receipt = recovered
            } else {
                _ = try await cutoverRetentionCount()
                receipt = try await submitCutoverBackup(intent, project: project, existingID: previous?.id)
            }
            return try await reportCutoverBackup(receipt)
        } catch ClientError.outcomeUnknown(let id) {
            return CutoverBackupReport(command_id: id, command_outcome: "unknown")
        }
    }

    private func retryRejectedCutoverBackup(_ intent: OwnerIntent, project: String, operation: String) async throws -> CommandReceipt {
        guard let scope = binding?.scope else { throw ClientError.pairingRequired }
        let stamp = authorityStamp
        let commandID = try exactFeatureCommand(intent, scope: scope)
        guard try await recoverRejectedCutoverCommand(commandID, operation: operation) != nil else { throw ClientError.stale }
        _ = try await cutoverRetentionCount()
        try checkStamp(stamp)
        try retireExactTerminalFeature(intent, commandID: commandID, scope: scope)
        return try await submitCutoverBackup(intent, project: project, existingID: nil, expectedAuthority: (scope, stamp))
    }

    private func submitCutoverBackup(
        _ intent: OwnerIntent, project: String, existingID: String?,
        expectedAuthority: (scope: InstallationScope, stamp: UUID)? = nil
    ) async throws -> CommandReceipt {
        let (ready, signal) = AsyncThrowingStream<Void, Error>.makeStream(bufferingPolicy: .bufferingOldest(1))
        return try await withThrowingTaskGroup(of: Void.self) { group in
            group.addTask { await self.signalCutoverReadiness(signal) }
            defer { group.cancelAll() }
            var listener = ready.makeAsyncIterator()
            guard try await listener.next() != nil else { throw ClientError.stale }
            if let expectedAuthority {
                try checkStamp(expectedAuthority.stamp)
                guard binding?.scope == expectedAuthority.scope else { throw ClientError.stale }
            }
            let verify: @Sendable () async throws -> Void = { try await self.readCutoverProject(project) }
            if let existingID {
                return try await retryOwnerCommand(existingID, matching: intent, verifyTarget: verify)
            }
            return try await sendOwnerCommand(intent, feature: .init(scope: intent.target), verifyTarget: verify)
        }
    }

    private func signalCutoverReadiness(_ signal: AsyncThrowingStream<Void, Error>.Continuation) async {
        do {
            try await watch(silenceLimit: .seconds(10), apply: { _, _, _ in }) { phase in
                if phase == .current {
                    signal.yield(())
                    signal.finish()
                }
                if phase == .stale { signal.finish(throwing: ClientError.offline) }
            }
            signal.finish()
        } catch { signal.finish(throwing: error) }
    }

    private func reportCutoverBackup(_ receipt: CommandReceipt) async throws -> CutoverBackupReport {
        var result = CutoverBackupReport(command_id: receipt.id, command_outcome: receipt.outcome,
                                         operation_id: receipt.operationID)
        guard receipt.outcome == "succeeded" else { return result }
        guard let operation = receipt.operationID else { throw ClientError.invalidResponse }
        let published = try Projection(body: receipt.body, etag: nil).decode(CutoverBackupGeneration.self)
        let readBack = try await read(.init(["v1", "backups", operation], reusable: false))
            .decode(CutoverBackupGeneration.self)
        guard try published.verificationTime(id: operation) == readBack.verificationTime(id: operation),
              published.manifest_sha256 == readBack.manifest_sha256 else { throw ClientError.integrity }
        result.backup_id = readBack.backup_id
        result.manifest_sha256 = readBack.manifest_sha256
        result.verified_at = readBack.verified_at
        result.backup_keep_count = try await cutoverRetentionCount()
        return result
    }

    private func cutoverRetentionCount() async throws -> Int {
        let retention = try await read(.init(["v1", "queries", "backup_retention_get"], reusable: false))
            .decode(CutoverBackupRetention.self)
        guard retention.backup_keep_count == 2 else { throw ClientError.invalidResponse }
        return retention.backup_keep_count
    }
}
