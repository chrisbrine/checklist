import Foundation
import GRDB

/// Durable storage reconciliation is separate from immutable evidence manifests.
struct ManagedFileLoss: Codable {
    private static let prefix = "storage-managed-loss:"
    private let format: Int
    let authority: String
    let family: String
    let recordID: String
    let projectID: String?
    let taskID: String?
    let relativePath: String
    let kind: String
    let expectedSHA256: String?
    let expectedSize: Int64?
    let executable: Bool
    let linkTarget: String?
    let lastKnownSHA256: String?
    let lastKnownSize: Int64?
    let foundAt: String

    private enum CodingKeys: String, CodingKey {
        case format, authority, family, kind, executable
        case recordID = "record_id", projectID = "project_id", taskID = "task_id"
        case relativePath = "relative_path", expectedSHA256 = "expected_sha256", expectedSize = "expected_size"
        case linkTarget = "link_target", lastKnownSHA256 = "last_known_sha256", lastKnownSize = "last_known_size"
        case foundAt = "found_at"
    }

    private init(requirement: ManagedFileRequirement, foundAt: String) {
        let descriptor = requirement.descriptor
        format = 1
        authority = requirement.authority
        family = requirement.family
        recordID = requirement.recordID
        projectID = requirement.projectID
        taskID = requirement.taskID
        relativePath = descriptor.relativePath
        kind = descriptor.kind
        expectedSHA256 = descriptor.expectedSHA256
        expectedSize = descriptor.expectedSize
        executable = descriptor.executable
        linkTarget = descriptor.linkTarget
        lastKnownSHA256 = descriptor.expectedSHA256 ?? requirement.lastKnownSHA256
        lastKnownSize = descriptor.expectedSize ?? descriptor.linkTarget.map {Int64($0.utf8.count)} ?? requirement.lastKnownSize
        self.foundAt = foundAt
    }

    var json: JSON {
        var details: JSON = ["format":format,"family":family,"record_id":recordID,
            "relative_path":relativePath,"kind":kind,"found_at":foundAt,"state":"settled"]
        details["project_id"] = projectID
        details["task_id"] = taskID
        details["last_known_sha256"] = lastKnownSHA256
        details["last_known_size"] = lastKnownSize
        if family == "source_capture" {details["capture_state"] = "incomplete"}
        return details
    }

    static func load(_ db: Database, projectID: String? = nil, includeGlobal: Bool = false,
                     check: () throws -> Void = {}, retain: ((Int) throws -> Void)? = nil) throws -> [String:ManagedFileLoss] {
        let query = """
            SELECT key,value FROM metadata WHERE key GLOB 'storage-managed-loss:*'
              AND (? IS NULL OR json_extract(value,'$.project_id')=?
                   OR (? AND json_extract(value,'$.project_id') IS NULL))
            """
        let rows = try Row.fetchCursor(db,sql:query,arguments:[projectID,projectID,includeGlobal])
        var result: [String:ManagedFileLoss] = [:]
        while let row = try rows.next() {
            try check()
            let key: String = row["key"], value: String = row["value"]
            try retain?(192 + key.utf8.count + value.utf8.count)
            result[key] = try decode(value,key:key)
        }
        return result
    }

    static func recorded(_ registry: [String:ManagedFileLoss], for descriptor: StorageSnapshotObject,
                         authority: String) -> ManagedFileLoss? {
        guard !registry.isEmpty else {return nil}
        return registry[key(descriptor,authority:authority)]
    }

    static func recorded(_ db: Database, for descriptor: StorageSnapshotObject, authority: String) throws -> ManagedFileLoss? {
        let key = key(descriptor,authority:authority)
        return try String.fetchOne(db,sql:"SELECT value FROM metadata WHERE key=?",arguments:[key]).map {try decode($0,key:key)}
    }

    static func record(_ db: Database, requirement: ManagedFileRequirement, foundAt: String) throws -> ManagedFileLoss {
        let key = key(requirement.descriptor,authority:requirement.authority)
        if let saved = try String.fetchOne(db,sql:"SELECT value FROM metadata WHERE key=?",arguments:[key]) {
            let prior = try decode(saved,key:key)
            guard prior.projectID == requirement.projectID, prior.recordID == requirement.recordID else {
                throw StorageSnapshotFailure.unsupportedAuthority
            }
            return prior
        }
        let value = ManagedFileLoss(requirement:requirement,foundAt:foundAt)
        let json = String(decoding:try JSONEncoder().encode(value),as:UTF8.self)
        _ = try decode(json,key:key)
        try db.execute(sql:"INSERT INTO metadata(key,value) VALUES (?,?)",arguments:[key,json])
        return value
    }

    static func exists(_ files: StorageObjectFiles, descriptor: StorageSnapshotObject, relativePath: String? = nil) throws -> Bool {
        let path = relativePath ?? descriptor.relativePath
        switch descriptor.kind {
        case "file": return try files.regularFileExists(path)
        case "symlink": return try files.symbolicLinkExists(path)
        default: throw StorageSnapshotFailure.unsupportedAuthority
        }
    }

    private static func key(_ descriptor: StorageSnapshotObject, authority: String) -> String {
        let fields = [authority,descriptor.relativePath,descriptor.kind,descriptor.expectedSHA256 ?? "",
            descriptor.expectedSize.map(String.init) ?? "",descriptor.executable ? "1" : "0",descriptor.linkTarget ?? ""]
        return prefix + StorageObjectFiles.sha(Data(fields.joined(separator:"\u{0}").utf8))
    }

    private static func decode(_ raw: String, key: String) throws -> ManagedFileLoss {
        let receipt = try JSONDecoder().decode(Self.self,from:Data(raw.utf8))
        let parts = try StorageObjectFiles.parts(receipt.relativePath)
        let namespaces = ["attachment_preview":"objects", "project_icon":"icons","source_capture":"source-captures",
            "source_execution_output":"source-executions","finalized_attachment_import":"objects","historical_backup_catalog":"objects"]
        let descriptor = StorageSnapshotObject(relativePath:receipt.relativePath,kind:receipt.kind,
            expectedSHA256:receipt.expectedSHA256,expectedSize:receipt.expectedSize,executable:receipt.executable,
            linkTarget:receipt.linkTarget,authorities:[])
        guard receipt.format == 1, let namespace = namespaces[receipt.family], parts.first == namespace, parts.count >= 2,
              !receipt.authority.contains("\0"), !receipt.recordID.isEmpty, receipt.projectID != "",
              (receipt.family == "historical_backup_catalog") == (receipt.projectID == nil),
              ["file","symlink"].contains(receipt.kind), StoredClock.shared.date(from:receipt.foundAt) != nil,
              [receipt.expectedSHA256,receipt.lastKnownSHA256].compactMap({$0}).allSatisfy(validDigest),
              [receipt.expectedSize,receipt.lastKnownSize].compactMap({$0}).allSatisfy({$0 >= 0}),
              Self.key(descriptor,authority:receipt.authority) == key else {throw StorageSnapshotFailure.unsupportedAuthority}
        let expectedAuthority: String
        switch receipt.family {
        case "attachment_preview": expectedAuthority = "attachment:" + receipt.recordID + ":preview"
        case "project_icon": expectedAuthority = "project:" + receipt.recordID + ":icon"
        case "source_capture": expectedAuthority = "source_capture:" + receipt.recordID
        case "source_execution_output": expectedAuthority = "source_execution:" + receipt.recordID + ":output"
        case "finalized_attachment_import": expectedAuthority = "storage_job:" + receipt.recordID + ":final:original"
        case "historical_backup_catalog": expectedAuthority = "metadata:" + receipt.recordID + ":historical_catalog"
        default: throw StorageSnapshotFailure.unsupportedAuthority
        }
        guard receipt.authority == expectedAuthority else {throw StorageSnapshotFailure.unsupportedAuthority}
        return receipt
    }

    static func validDigest(_ value: String) -> Bool {
        value.utf8.count == 64 && value.utf8.allSatisfy {(48...57).contains($0) || (97...102).contains($0)}
    }
}

struct ManagedDoneDescriptor: Hashable {
    let sha: String?
    let size: Int64?
    let kind: String?

    func matches(_ object: StorageSnapshotObject) -> Bool {
        (object.expectedSHA256 == nil || object.expectedSHA256 == sha)
            && (object.expectedSize == nil || object.expectedSize == size)
            && object.kind == kind
    }
}

extension ManagedFileLoss {
    static func doneEvidenceOmissions(_ db: Database, projectID: String? = nil, permitLegacyUnknownAbsence: Bool = false,
                                      check: () throws -> Void = {},
                                      requireEnvelope: ((Row) throws -> Void)? = nil,
                                      retain: ((Int) throws -> Void)? = nil) throws -> [Data:Set<ManagedDoneDescriptor>] {
        let rows = try Row.fetchCursor(db,sql:"SELECT " + CommandRouter.canonicalRecordColumns + ", "
            + StorageSnapshotWorkingBytes.envelopeLength
            + " FROM records WHERE type='storage_job' AND json_extract(data,'$.cause')='done_evidence'"
            + (projectID == nil ? "" : " AND project_id=CAST(? AS TEXT)"),
            arguments:projectID.map {StatementArguments([Data($0.utf8)])} ?? StatementArguments())
        var cleaned: [Data:Set<ManagedDoneDescriptor>] = [:]
        func add(_ object: ManagedDoneDescriptor, path: String) throws {
            let bytes = Data(path.utf8)
            guard cleaned[bytes]?.contains(object) != true else {return}
            try retain?(160 + bytes.count + (object.sha?.utf8.count ?? 0) + (object.kind?.utf8.count ?? 0))
            cleaned[bytes,default:[]].insert(object)
        }
        while let row = try rows.next() {
            try autoreleasepool {
                try check()
                try requireEnvelope?(row)
                let receipt = try GRDBRecordEnvelopeAdapter.decode(row).object
                try CommandRouter.visitTicketObjectDeletionObjects(db,receipt:receipt) {object in
                    try check()
                    let state = object["state"] as? String
                    let legacyAbsence = permitLegacyUnknownAbsence && state == "already_missing" && receipt["cleanup_absence_protocol"] == nil
                        && object["absence_without_unlink"] as? Bool != true
                    guard state == "removed" || legacyAbsence,
                          let path = object["relative_path"] as? String else {return}
                    try add(.init(sha:object["sha256"] as? String,size:(object["size"] as? NSNumber)?.int64Value,
                                  kind:object["kind"] as? String),path:path)
                }
            }
        }
        try TicketCleanupRemovalFence.visit(db,check:check) {fence in
            try add(.init(sha:fence.sha256,size:fence.size,kind:fence.kind),path:fence.relativePath)
        }
        return cleaned
    }
}
