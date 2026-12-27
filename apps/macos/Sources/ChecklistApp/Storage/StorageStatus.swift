import ChecklistTransport
import Foundation

package struct StorageStatus {
    package struct Verification {
        package let backup: String
        package let time: Date

        init?(_ record: WatchValue) {
            guard let backup = record["backup_id"].storageID,
                  let time = record["verified_at"].storageDate else { return nil }
            self.backup = backup
            self.time = time
        }
    }

    package let latest: WatchValue
    package let verifiedBackup: Verification?
    package let rehearsal: Verification?
    package let automaticStatus: String?
    package let nextRun: Date?
    package let managedBytes: Int64?
    package let retainedBytes: Int64?
    package let attention: BackupAttention?

    init(_ data: WatchValue, scope: InstallationScope) {
        latest = data["latest"]
        verifiedBackup = Verification(data["last_verified_backup"]) ?? (latest["state"].string == "complete" ? Verification(latest) : nil)
        rehearsal = Verification(data["last_verified_rehearsal"])
        let automatic = data["automatic_backup"]
        let unobserved = automatic["status"].string == "unobserved"
        automaticStatus = unobserved ? "Schedule unobserved" : automatic["status"].string?.capitalized
        nextRun = unobserved ? nil : automatic["next_run_at"].storageDate
        managedBytes = data["managed_bytes"].nonnegativeBytes
        retainedBytes = data["retained_bytes"].nonnegativeBytes
        attention = BackupAttention(latest, scope: scope)
    }
}

extension StorageClient {
    package func storageStatus() async throws -> StorageStatus? {
        let scope = try await scope()
        let data = try await optionalRead("storage_status")
        try await verifyScope(scope, project: nil)
        return data.map { StorageStatus($0, scope: scope) }
    }
}

package struct BackupAttention: Equatable {
    package let id: String
    package let latest: WatchValue
    let scope: InstallationScope?

    init?(_ latest: WatchValue, scope: InstallationScope? = nil) {
        guard latest["state"].string == "incomplete", latest["failure_code"].string == "NOT_FOUND",
              latest["attention_dismissed_at"] == .null, let id = latest["backup_id"].storageID else { return nil }
        self.id = id
        self.latest = latest
        self.scope = scope
    }

    package var links: [BackupAttentionLink] {
        guard let project = latest["project_id"].storageID else { return [] }
        let ticket = latest["task_id"].storageID
        let request = latest["request_id"].storageID
        let note = latest["note_id"].storageID
        return [
            ticket.map { .init("Open affected ticket", .ticket(project: project, id: $0)) },
            request.map { .init("Open request", .request(project: project, id: $0)) },
            ticket.flatMap { ticket in note.map { .init("Open note", .note(project: project, ticket: ticket, id: $0)) } }
        ].compactMap { $0 }
    }

    package func verifyLink(_ link: StorageLink, using client: StorageClient) async throws {
        guard links.contains(where: { $0.id == link }),
              try await client.storageStatus()?.attention == self,
              let project = latest["project_id"].storageID else { throw ClientError.stale }
        try await client.verifyScope(scope, project: project)
    }

    package func dismiss() throws -> StorageIntent {
        try StorageIntent("backup_attention_dismiss", key: id, fields: ["failure_id": .string(id)],
                          check: .init(path: ["v1", "queries", "storage_status"], field: ["latest"],
                                       value: latest, scope: scope, receipt: .backupDismissed(id)))
    }
}

package struct BackupAttentionLink: Identifiable {
    let title: String
    package let id: StorageLink

    init(_ title: String, _ id: StorageLink) {
        self.title = title
        self.id = id
    }
}

struct StorageRefresh: Equatable {
    let server: UUID?
    let local: UUID
}

extension WatchValue {
    var storageID: String? { string.flatMap { $0.isEmpty ? nil : $0 } }

    fileprivate var storageDate: Date? {
        guard let string else { return nil }
        return try? Date.ISO8601FormatStyle(includingFractionalSeconds: string.contains(".")).parse(string)
    }

    fileprivate var nonnegativeBytes: Int64? { integer.flatMap { $0 >= 0 ? $0 : nil } }
}
