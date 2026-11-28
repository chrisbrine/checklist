import Foundation
import GRDB

/// Done-evidence cleanup retains immutable capture records and submitted
/// manifests. Publish exact removal authority before changing their files.
struct TicketCleanupRemovalFence: Codable {
    private static let prefix = "ticket-cleanup-removal-fence:"
    let relativePath: String
    let kind: String
    let sha256: String
    let size: Int64
    let receiptID: String

    private var key: String {
        // Names cannot contain NUL. The hash also binds all descriptor fields
        // so an old cleanup cannot account for a new file at the same path.
        Self.prefix + hash(Data("\(relativePath)\0\(kind)\0\(sha256)\0\(size)".utf8))
    }

    static func forObject(_ object: JSON, receiptID: String) throws -> Self? {
        guard let path = object["relative_path"] as? String,
              path.hasPrefix("source-captures/") || path.hasPrefix("objects/") else { return nil }
        guard let kind = object["kind"] as? String, let sha = object["sha256"] as? String,
              let size = try? ArchiveCleanupJob.integer(object["size"]) else { throw invalid() }
        let fence = Self(relativePath:path,kind:kind,sha256:sha,size:size,receiptID:receiptID)
        try fence.validate()
        return fence
    }

    private func validate() throws {
        let parts = try StorageObjectFiles.parts(relativePath)
        let capture = parts.count >= 4 && parts[0] == "source-captures" &&
            (parts.count == 4 && parts[3] == "manifest.json" || parts.count >= 5 && parts[3] == "source")
        let preview = parts.count >= 2 && parts[0] == "objects" && kind == "file"
        guard capture || preview, kind == "file" || kind == "symlink",
              UUID(uuidString:receiptID) != nil, size >= 0, sha256.utf8.count == 64,
              sha256.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) }) else { throw Self.invalid() }
    }

    func commit(_ db: Database) throws {
        guard !db.isInsideTransaction else { throw Self.invalid() }
        let bytes = try JSONEncoder().encode(self)
        try db.execute(sql:"INSERT OR REPLACE INTO metadata(key,value) VALUES (?,?)",
                       arguments:[key,String(decoding:bytes,as:UTF8.self)])
    }

    func clear(_ db: Database) throws {
        guard db.isInsideTransaction else { throw Self.invalid() }
        try db.execute(sql:"DELETE FROM metadata WHERE key=?",arguments:[key])
    }

    static func visit(_ db: Database, check: () throws -> Void = {},
                      _ visit: (TicketCleanupRemovalFence) throws -> Void) throws {
        let rows = try Row.fetchCursor(db,sql:"""
            SELECT key, CASE WHEN length(CAST(value AS BLOB)) <= 65536 THEN value END AS payload
            FROM metadata WHERE key>=? AND key<? ORDER BY key
            """,arguments:[prefix,prefix + "~"])
        while let row = try rows.next() {
            try check()
            guard let raw: String = row["payload"] else { throw invalid() }
            let fence = try JSONDecoder().decode(Self.self,from:Data(raw.utf8))
            try fence.validate()
            guard fence.key == (row["key"] as String) else { throw invalid() }
            try visit(fence)
        }
    }

    private static func invalid() -> CoreError {
        CoreError("CLEANUP_INTENT_INVALID","The removal fence requires an exact managed file descriptor.")
    }
}
