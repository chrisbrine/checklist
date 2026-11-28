import Foundation
import GRDB
import Darwin

/// CL-70: files that a command writes before its transaction commits.
///
/// - A source capture records a pending marker in `staging/source-captures/` before any
///   capture file exists. Commit removes the marker. A failed command removes its own capture
///   when no `source_capture` record names it; startup does the same for every marker left
///   by a crash. A capture that a committed record names is never removed.
/// - A managed import already records its durable job before any file. Startup settles a job
///   that stayed without a receipt for the grace period and removes only its own unreferenced
///   stage and final files. A committed or referenced object is never removed.
struct PendingSourceCapture {
    let id: String
    let namespace: String
    var directory: String { "source-captures/" + namespace + "/" + id }
    var marker: String { "staging/source-captures/" + id + ".json" }
}

extension CommandRouter {
    static let abandonedImportGrace: TimeInterval = 7 * 86_400

    func recordPendingSourceCapture(_ capture: PendingSourceCapture) throws {
        let body: JSON = ["id": capture.id, "namespace": capture.namespace, "created_at": now()]
        try StorageObjectFiles(root: root).writeNew(capture.marker, bytes: Data((try jsonString(body)).utf8))
    }

    /// After commit: the record now names the capture, so only the marker goes.
    func settlePendingSourceCaptures(_ captures: [PendingSourceCapture]) {
        guard !captures.isEmpty, let files = try? StorageObjectFiles(root: root) else { return }
        for capture in captures { _ = try? removeManagedFile(files, relative: capture.marker) }
    }

    /// After a failed command. The record check runs in its own read, after the failed
    /// transaction has rolled back, so a capture that did commit is kept.
    @discardableResult
    func discardUncommittedSourceCaptures(_ db: Database, _ captures: [PendingSourceCapture]) -> [String] {
        var removed: [String] = []
        guard !captures.isEmpty, let files = try? StorageObjectFiles(root: root) else { return removed }
        for capture in captures {
            do {
                let id = Data(capture.id.utf8)
                let committed = try Bool.fetchOne(db,sql:"SELECT EXISTS(SELECT 1 FROM records WHERE id=CAST(? AS TEXT) AND type='source_capture')",arguments:[id]) == true
                if !committed, try !hasCommittedCaptureReference(db,capture:capture),
                   try removeManagedTree(files, relative: capture.directory) { removed.append(capture.id) }
                _ = try removeManagedFile(files, relative: capture.marker)
            } catch {
                // The marker stays; startup retries this capture conservatively.
            }
        }
        return removed
    }

    /// Backup also treats an embedded capture in a submission as a file
    /// authority. A missing top-level row does not make that tree orphaned.
    private func hasCommittedCaptureReference(_ db: Database, capture: PendingSourceCapture) throws -> Bool {
        let id = Data(capture.id.utf8), relative = capture.directory + "/source"
        let paths = [Data(relative.utf8),Data(root.appendingPathComponent(relative).path.utf8)]
        return try Bool.fetchOne(db,sql:"""
            SELECT EXISTS(
                SELECT 1 FROM records WHERE type IN ('manifest','source_execution') AND
                CASE WHEN json_valid(data) THEN CASE type
                    WHEN 'manifest' THEN
                        json_extract(data,'$.evidence.source_capture.id')=CAST(? AS TEXT) OR
                        json_extract(data,'$.evidence.source_capture.snapshot_path') IN (CAST(? AS TEXT),CAST(? AS TEXT))
                    WHEN 'source_execution' THEN
                        json_extract(data,'$.source_capture_id')=CAST(? AS TEXT) OR
                        json_extract(data,'$.working_directory') IN (CAST(? AS TEXT),CAST(? AS TEXT))
                    ELSE 1 END
                ELSE 1 END
            )
            """,arguments:StatementArguments([id] + paths + [id] + paths)) ?? true
    }

    /// Startup only: no command of this router is in flight yet.
    func sweepPendingSourceCaptures(_ db: Database) throws {
        let files = try StorageObjectFiles(root: root)
        guard let markers = try? managedDirectoryEntries(files, relative: "staging/source-captures") else { return }
        var captures: [PendingSourceCapture] = []
        for name in markers where name.hasSuffix(".json") {
            let id = String(name.dropLast(".json".count))
            guard UUID(uuidString: id) != nil, let data = try? files.read("staging/source-captures/" + name, maximum: 65_536),
                  let body = (try? JSONSerialization.jsonObject(with: data)) as? JSON, body["id"] as? String == id,
                  let namespace = body["namespace"] as? String, namespace.range(of: "^project-[0-9a-f]{64}$", options: .regularExpression) != nil else { continue }
            captures.append(PendingSourceCapture(id: id, namespace: namespace))
        }
        discardUncommittedSourceCaptures(db, captures)
    }

    /// The durable journal reserves principal+UUID before publication, including when a
    /// startup cleanup cannot read the destination marker. Unknown journals fail closed.
    /// Also used before command preparation, so competing methods cannot start file work.
    func requirePendingExportIntent(command: String,digest: String,caller: Caller) throws {
        let files = try StorageObjectFiles(root:root)
        for journal in try pendingExportJournals(files) {
            guard let data = try? files.read(journal,maximum:65_536),
                  let export = ExportPublication.pending(from:data,journal:journal) else {
                throw StoreRecovery.required("pending_export_intent_unavailable")
            }
            if EnvelopeStorageIdentity.equal(export.principal,caller.principal),
               EnvelopeStorageIdentity.equal(export.command,command),
               !EnvelopeStorageIdentity.equal(export.digest,digest) {
                throw CoreError("IDEMPOTENCY_CONFLICT","This command ID already belongs to another original intent.")
            }
        }
    }

    private func pendingExportJournals(_ files: StorageObjectFiles) throws -> [String] {
        let names: [String]
        do { names = try managedDirectoryEntries(files,relative:"staging/pending-exports") }
        catch { if errno == ENOENT { return [] }; throw error }
        return names.filter { $0.hasSuffix(".json") && UUID(uuidString:String($0.dropLast(".json".count))) != nil }
            .map { "staging/pending-exports/" + $0 }
    }

    /// Startup only: an export whose pending record survived a crash. Its command's receipt
    /// decides: committed exports keep their folder (only the owner marker goes); uncommitted
    /// ones lose the folder that carries this command's marker and the recorded partial folder.
    func sweepPendingExports(_ db: Database) throws {
        let files = try StorageObjectFiles(root: root)
        for journal in try pendingExportJournals(files) {
            guard let data = try? files.read(journal, maximum: 65_536),
                  let body = (try? JSONSerialization.jsonObject(with:data)) as? JSON,
                  let sourceRoot = body["source_root"] as? String,EnvelopeStorageIdentity.equal(sourceRoot,root.path),
                  let export = ExportPublication.pending(from: data, journal: journal) else { continue }
            guard let committed = try exportReceiptCommitted(db,export:export) else { continue }
            reconcileExport(export, committed: committed)
        }
    }

    /// Startup only. A receipt-less job older than the grace period is abandoned: its
    /// command can no longer be retried with the same ID to reuse the staged bytes.
    func sweepAbandonedManagedImports(_ db: Database, now current: Date = Date()) throws {
        let files = try StorageObjectFiles(root: root)
        let formatter = StoredClock.shared
        // Cleanup receipts can contain hundreds of MB of unrelated object history.
        // Select import jobs before canonical decoding and drain each row's
        // Foundation temporaries rather than retaining the whole job corpus.
        // Malformed JSON still reaches canonical validation and refuses the sweep.
        // Fetch only integer identities before any recovery transaction writes.
        // GRDB cursors have undefined remaining rows after records are changed.
        let candidates = try Int64.fetchAll(db,sql:"""
            SELECT rowid FROM records
            WHERE rowid IN (SELECT rowid FROM records INDEXED BY records_scope WHERE type='storage_job')
              AND CASE WHEN json_valid(data) THEN CASE WHEN json_type(data)='object'
                  THEN json_extract(data,'$.kind')='attachment_import' ELSE 1 END ELSE 1 END
            ORDER BY rowid
            """)
        for rowID in candidates {
            try autoreleasepool {
                guard let row = try Row.fetchOne(db,sql:"SELECT " + Self.canonicalRecordColumns + " FROM records WHERE rowid=? AND type='storage_job'",arguments:[rowID]) else {return}
                var job = try GRDBRecordEnvelopeAdapter.decode(row,expectedType:"storage_job").object
                guard job["kind"] as? String == "attachment_import" else {return}
                try sweepAbandonedManagedImport(db,files:files,formatter:formatter,current:current,job:&job)
            }
        }
    }

    private func sweepAbandonedManagedImport(_ db: Database,files: StorageObjectFiles,formatter: StoredClock,current: Date,job: inout JSON) throws {
        if job["settled_reason"] as? String == "canceled_media_staging" {
            // Cancellation already committed its fence. Retry only its own
            // incomplete staging cleanup, without the abandonment grace period.
            if job["cancellation_cleanup_complete"] as? Bool != true { _ = try? finishCanceledMediaImport(db,job:job) }
            return
        }
        let resumesAbandonment = job["state"] as? String == "settled"
            && job["settled_reason"] as? String == "abandoned_without_receipt"
            && job["abandoned_cleanup_complete"] as? Bool == false
        guard resumesAbandonment || ["reserved", "staging", "finalized"].contains(job["state"] as? String ?? "") else { return }
        guard !db.isInsideTransaction,
              let created = (job["created_at"] as? String).flatMap(formatter.date(from:)), current.timeIntervalSince(created) >= Self.abandonedImportGrace,
              let principal = job["parent_principal"] as? String, let command = job["parent_command_id"] as? String, let digest = job["intent_digest"] as? String,
              let attachmentID = job["attachment_id"] as? String, let pid = job["project_id"] as? String else { return }
        let jobID = try StoredRecord(job, family: "storage_job").string("id")
        do {
            guard try managedImportReceipt(db, principal: principal, command: command, digest: digest) == nil else {return}
            do {
                _ = try scoped(db,attachmentID,pid,type:"attachment")
                return
            } catch let error as CoreError where error.code == "NOT_FOUND" {
                // Check path references as well as the prospective attachment ID.
            }
            let ownsPaths = try jobID == managedImportKey(principal:principal,command:command)
            let hasDescriptors = job["objects"] != nil && (job["objects"] as? [JSON])?.isEmpty != true
            if hasDescriptors && !ownsPaths { throw managedImportFailure("invalid_abandoned_job_ownership") }
            let objects = try hasDescriptors ? managedImportObjects(job) : []
            let paths = try objects.flatMap { object -> [String] in
                let descriptor = StoredRecord(object,family:"storage_job")
                return [try descriptor.string("stage"),try descriptor.string("final")]
            }
            let stageDirectory = "staging/attachment-imports/" + jobID
            var partials: [String] = []
            if ownsPaths {
                let names: [String]
                do { names = try managedDirectoryEntries(files,relative:stageDirectory) }
                catch where StorageFolderAccess.isMissing(error) { names = [] }
                partials = names.compactMap { name in
                    for prefix in ["original.partial-","preview.partial-"] where name.hasPrefix(prefix) {
                        if UUID(uuidString:String(name.dropFirst(prefix.count))) != nil {return stageDirectory + "/" + name}
                    }
                    return nil
                }
            }
            for path in paths + partials {
                guard try attachmentReferencesToObject(db,relative:path).isEmpty else {
                    throw managedImportFailure("staging_reference_retained")
                }
            }
            try StorageSnapshotRetention.requireNoCapture(root:files.root)
            if !resumesAbandonment {
                // A finalized original is required by backup. Commit the end of
                // that authority before any cleanup can remove its bytes.
                try withValidatedDomainTransaction(db) {
                    let latest = try self.record(db,jobID,type:"storage_job")
                    guard int(latest,"revision") == int(job,"revision") else {throw self.managedImportFailure("abandoned_job_changed")}
                    job["state"] = "settled"; job["settled_reason"] = "abandoned_without_receipt"; job["settled_at"] = now()
                    job["abandoned_cleanup_complete"] = paths.isEmpty && partials.isEmpty
                    job = self.revised(job)
                    try self.save(db,job,type:"storage_job"); return .commit
                }
            }
            guard job["abandoned_cleanup_complete"] as? Bool == false else {return}
            for path in paths {try removeManagedImportStage(db,files:files,path:path)}
            for path in partials { _ = try removeManagedFile(files,relative:path) }
            try withValidatedDomainTransaction(db) {
                job["abandoned_cleanup_complete"] = true
                job = self.revised(job)
                try self.save(db,job,type:"storage_job"); return .commit
            }
        } catch {
            // A committed settlement remains in force. Startup can finish the
            // same exact job without restoring required-file authority.
        }
    }

    // MARK: Store-relative removal that never follows a symlink

    func removeManagedFile(_ files: StorageObjectFiles, relative: String) throws -> Bool {
        try StorageSnapshotRetention.requireNoCapture(root:files.root)
        guard relative.hasPrefix("staging/") else {
            throw CoreError("CLEANUP_PATH_REFUSED","A staging cleanup can remove only a staged file.")
        }
        let (directory, name) = try files.parent(relative); defer { Darwin.close(directory) }
        var info = stat()
        if fstatat(directory, name, &info, AT_SYMLINK_NOFOLLOW) != 0 { if errno == ENOENT { return false }; throw CoreError("CLEANUP_IO", "A pending file could not be inspected.") }
        guard info.st_mode & S_IFMT == S_IFREG, unlinkat(directory, name, 0) == 0, fsync(directory) == 0 else { throw CoreError("CLEANUP_IO", "A pending file could not be removed.") }
        return true
    }

    func removeManagedTree(_ files: StorageObjectFiles, relative: String) throws -> Bool {
        try StorageSnapshotRetention.requireNoCapture(root:files.root)
        let parts = try StorageObjectFiles.parts(relative)
        guard parts.count == 3,parts[0] == "source-captures",
              parts[1].range(of:"^project-[0-9a-f]{64}$",options:.regularExpression) != nil,
              UUID(uuidString:parts[2]) != nil else {
            throw CoreError("CLEANUP_PATH_REFUSED","A capture cleanup can remove only a source capture directory.")
        }
        let parentFD: Int32, name: String
        do { (parentFD, name) = try files.parent(relative) } catch { if errno == ENOENT { return false }; throw error }
        defer { Darwin.close(parentFD) }
        var info = stat()
        if fstatat(parentFD, name, &info, AT_SYMLINK_NOFOLLOW) != 0 { if errno == ENOENT { return false }; throw CoreError("CLEANUP_IO", "A pending capture could not be inspected.") }
        guard info.st_mode & S_IFMT == S_IFDIR else { throw CoreError("CLEANUP_PATH_REFUSED", "A pending capture is not a directory.") }
        try removeContents(parentFD, name)
        guard unlinkat(parentFD, name, AT_REMOVEDIR) == 0, fsync(parentFD) == 0 else { throw CoreError("CLEANUP_IO", "A pending capture could not be removed.") }
        return true
    }

    func managedDirectoryEntries(_ files: StorageObjectFiles, relative: String) throws -> [String] {
        let (parentFD, name) = try files.parent(relative); defer { Darwin.close(parentFD) }
        return try directoryEntries(parentFD, name)
    }

    private func directoryEntries(_ parent: Int32, _ name: String) throws -> [String] {
        let fd = openat(parent, name, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
        guard fd >= 0 else { throw CoreError("CLEANUP_IO", "A pending directory could not be opened.",details:["posix_errno":errno]) }
        guard let stream = fdopendir(fd) else { Darwin.close(fd); throw CoreError("CLEANUP_IO", "A pending directory could not be read.") }
        defer { closedir(stream) }
        var names: [String] = []
        while let entry = readdir(stream) {
            let child = withUnsafePointer(to: &entry.pointee.d_name) { $0.withMemoryRebound(to: CChar.self, capacity: Int(MAXNAMLEN) + 1) { String(cString: $0) } }
            if child != ".", child != ".." { names.append(child) }
        }
        return names
    }

    private func removeContents(_ parent: Int32, _ name: String) throws {
        let fd = openat(parent, name, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
        guard fd >= 0 else { throw CoreError("CLEANUP_IO", "A pending directory could not be opened.") }
        defer { Darwin.close(fd) }
        for child in try directoryEntries(parent, name) {
            var info = stat()
            guard fstatat(fd, child, &info, AT_SYMLINK_NOFOLLOW) == 0 else { throw CoreError("CLEANUP_IO", "A pending entry could not be inspected.") }
            if info.st_mode & S_IFMT == S_IFDIR {
                try removeContents(fd, child)
                guard unlinkat(fd, child, AT_REMOVEDIR) == 0 else { throw CoreError("CLEANUP_IO", "A pending directory could not be removed.") }
            } else {
                guard unlinkat(fd, child, 0) == 0 else { throw CoreError("CLEANUP_IO", "A pending file could not be removed.") }
            }
        }
    }
}
