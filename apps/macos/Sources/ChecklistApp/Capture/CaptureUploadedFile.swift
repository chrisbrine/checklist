import ChecklistOwner
import ChecklistTransport
import Foundation

struct CaptureUploadedFile: Codable, Sendable {
    let ticket: String
    let revision: Int64
    let expiresAt: Date
    let upload: String
    let object: String
    let series: String
    let version: Int64

    init(_ row: WatchValue, ticket: WatchID, revision: Int64, file: StagedTicketAttachment) throws {
        guard row["size"].integer == file.bytes, row["sha256"].string == file.digest,
              row["state"].string == "reserved" else { throw ClientError.integrity }
        upload = try Self.uuid(row, "upload_id")
        object = try Self.uuid(row, "object_id")
        series = try Self.uuid(row, "object_series_id")
        version = try row.requiredRevision("object_version")
        expiresAt = try Self.expiration(row)
        self.ticket = ticket.id
        self.revision = revision
    }

    func fields(for ticket: WatchID, file: StagedTicketAttachment) -> [String: WatchValue] {
        ["staged_upload": .string(upload), "task_id": .string(ticket.id), "name": .string(file.name),
         "expected_sha256": .string(file.digest), "expected_revision": .integer(revision)]
    }

    func checkAttachment(_ row: WatchValue, ticket: WatchID, file: StagedTicketAttachment) throws {
        guard row["project_id"].string.opaqueID == ticket.project.opaqueID,
              row["task_id"].string.opaqueID == ticket.id.opaqueID,
              row["id"].string.opaqueID == series.opaqueID,
              row["object_id"].string.opaqueID == object.opaqueID,
              row["object_version"].integer == version,
              row["name"].string.opaqueID == file.name.opaqueID, row["sha256"].string == file.digest,
              row["size"].integer == file.bytes, row["mode"].string == "managed",
              row["availability"].string == "available" else { throw ClientError.integrity }
    }

    private static func uuid(_ row: WatchValue, _ key: String) throws -> String {
        let raw = try row.requiredText(key)
        guard UUID(uuidString: raw) != nil else { throw ClientError.invalidResponse }
        return raw
    }

    private static func expiration(_ row: WatchValue) throws -> Date {
        let raw = try row.requiredText("expires_at")
        let iso = ISO8601DateFormatter()
        iso.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        guard let expiry = iso.date(from: raw) ?? ISO8601DateFormatter().date(from: raw)
        else { throw ClientError.invalidResponse }
        return expiry
    }
}
