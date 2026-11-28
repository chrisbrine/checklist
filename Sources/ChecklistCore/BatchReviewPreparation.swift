import Foundation
import GRDB

/// Runs the real verdict logic in order against a private TEMP overlay. The
/// underlying read-only database never changes during preparation. Savepoints
/// also roll back the overlay, including provisional returns to implementation.
final class BatchReviewOverlay {
    static let label = "checklist.batch-review-preparation"
    static let method = "batch_review_record"
    private static let contextKey = "ChecklistCore.BatchReviewOverlay"
    static var current: BatchReviewOverlay? {
        Thread.current.threadDictionary[contextKey] as? BatchReviewOverlay
    }

    let router: CommandRouter
    let files: CommandPreparation
    var references: TaskReferenceFrame?
    var objects: [String: FileIdentity] = [:]
    var captures: [String: (record: JSON, observation: [String: String])] = [:]

    init(router: CommandRouter, files: CommandPreparation) {
        self.router = router
        self.files = files
    }

    func withContext<T>(_ body: () throws -> T) rethrows -> T {
        let thread = Thread.current.threadDictionary
        let previous = thread[Self.contextKey]
        thread[Self.contextKey] = self
        defer { thread[Self.contextKey] = previous }
        return try body()
    }

    static func install(_ db: Database) throws {
        let text = "TEXT COLLATE " + SchemaMigrations.storageCollation
        try db.execute(sql: """
            CREATE TEMP TABLE review_records (
                id \(text) PRIMARY KEY, project_id \(text), type \(text) NOT NULL,
                revision INTEGER NOT NULL, data \(text) NOT NULL, rid INTEGER NOT NULL
            );
            CREATE INDEX temp.review_records_scope ON review_records(project_id,type);
            CREATE TEMP VIEW records(rowid,id,project_id,type,revision,data) AS
                SELECT rid,id,project_id,type,revision,data FROM temp.review_records
                UNION ALL
                SELECT s.rowid,s.id,s.project_id,s.type,s.revision,s.data FROM main.records s
                WHERE NOT EXISTS(SELECT 1 FROM temp.review_records o WHERE o.id=s.id);
            CREATE TEMP TRIGGER review_record_insert INSTEAD OF INSERT ON records BEGIN
                SELECT RAISE(ABORT,'duplicate prepared record')
                WHERE EXISTS(SELECT 1 FROM main.records WHERE id=NEW.id);
                INSERT INTO review_records(id,project_id,type,revision,data,rid)
                VALUES(NEW.id,NEW.project_id,NEW.type,NEW.revision,NEW.data,
                       4611686018427387904+(SELECT COALESCE(MAX(rowid),0) FROM review_records)+1);
            END;
            CREATE TEMP TRIGGER review_record_update INSTEAD OF UPDATE ON records BEGIN
                SELECT RAISE(ABORT,'prepared record identity changed') WHERE NEW.id IS NOT OLD.id;
                INSERT INTO review_records(id,project_id,type,revision,data,rid)
                VALUES(NEW.id,NEW.project_id,NEW.type,NEW.revision,NEW.data,OLD.rowid)
                ON CONFLICT(id) DO UPDATE SET project_id=excluded.project_id,type=excluded.type,
                    revision=excluded.revision,data=excluded.data;
            END;
            CREATE TEMP TABLE review_events (
                offset INTEGER PRIMARY KEY, id \(text) NOT NULL UNIQUE, project_id \(text),
                entity_id \(text), actor \(text) NOT NULL, kind \(text) NOT NULL,
                occurred_at \(text) NOT NULL, data \(text) NOT NULL
            );
            CREATE TEMP VIEW events(seq,id,project_id,entity_id,actor,kind,occurred_at,data) AS
                SELECT seq,id,project_id,entity_id,actor,kind,occurred_at,data FROM main.events
                UNION ALL
                SELECT (SELECT COALESCE((SELECT seq FROM main.sqlite_sequence WHERE name='events'),0))
                    + offset,id,project_id,entity_id,actor,kind,occurred_at,data FROM temp.review_events;
            CREATE TEMP TRIGGER review_event_insert INSTEAD OF INSERT ON events BEGIN
                INSERT INTO review_events(id,project_id,entity_id,actor,kind,occurred_at,data)
                VALUES(NEW.id,NEW.project_id,NEW.entity_id,NEW.actor,NEW.kind,NEW.occurred_at,NEW.data);
            END;
            CREATE TEMP TABLE review_metadata (key \(text) PRIMARY KEY, value \(text) NOT NULL);
            CREATE TEMP VIEW metadata(key,value) AS
                SELECT key,value FROM temp.review_metadata
                UNION ALL
                SELECT s.key,s.value FROM main.metadata s
                WHERE NOT EXISTS(SELECT 1 FROM temp.review_metadata o WHERE o.key=s.key);
            CREATE TEMP TRIGGER review_metadata_insert INSTEAD OF INSERT ON metadata BEGIN
                SELECT RAISE(ABORT,'unexpected prepared metadata change')
                WHERE NEW.key NOT GLOB 'ticket-cleanup-retries:*' AND NEW.key NOT GLOB 'ticket-cleanup-next:*';
                INSERT OR REPLACE INTO review_metadata(key,value) VALUES(NEW.key,NEW.value);
            END;
            """)
    }
}

private struct PreparedBatchReview {
    struct Publication {
        let sql: String
        let rows: [StatementArguments]

        init(_ db: Database, reading select: String, writing sql: String) throws {
            self.sql = sql
            rows = try Row.fetchAll(db, sql: select).map {
                StatementArguments($0.databaseValues)
            }
        }

        func apply(_ db: Database, deadline: MaintenanceDeadline) throws {
            let statement = try db.cachedStatement(sql: sql)
            for arguments in rows {
                try deadline.check()
                try statement.execute(arguments: arguments)
            }
        }
    }

    let version: Int64
    let data: JSON
    let encodedData: String
    let cursorScope: String
    let publications: [Publication]
    let objects: [String: FileIdentity]
    let captures: [(record: JSON, observation: [String: String])]
}

private enum BatchReviewPreparation {
    case replay(JSON)
    case publish(PreparedBatchReview)
}

enum BatchReviewAdmission {
    case ordinary
    case backupQueueHead
}

extension CommandRouter {
    /// Only publication takes the gate and writer. A late preparation
    /// refusal has no durable effects, even after multiple members ran.
    func executeBatchReview(params: JSON, caller: Caller, expectedGeneration: String?, admission: BatchReviewAdmission) throws -> JSON {
        let method = BatchReviewOverlay.method
        let command = try text(params, "command_id", max: 100)
        guard UUID(uuidString: command) != nil else { throw CoreError("INVALID_INPUT", "command_id must be a UUID.") }
        try requireNamedStoreRoot()
        let digest = hash(Data((method + (try jsonString(params))).utf8))
        let encodedCommand = try jsonString(["command_id": command]).dropLast()
        var configuration = Configuration()
        configuration.readonly = true
        configuration.label = BatchReviewOverlay.label
        configuration.prepareDatabase { db in
            try SchemaMigrations.installStorageCollation(db)
            Self.installTicketSearchFunctions(db)
            try db.execute(sql: "PRAGMA temp_store=MEMORY")
            try BatchReviewOverlay.install(db)
        }
        let observer = try DatabaseQueue(path: root.appendingPathComponent("checklist.sqlite").path, configuration: configuration)
        defer { try? observer.close() }

        // Admission is retried without holding the gate, writer or a reader
        // transaction. Each changed snapshot gets a fresh preparation.
        let retryUntil = ProcessInfo.processInfo.systemUptime + 25
        for _ in 0..<8 {
            let files = try prepareCommandFiles(method: method, params: params, caller: caller)
            let overlay = BatchReviewOverlay(router: self, files: files)
            let prepared = try observer.inDatabase { db -> BatchReviewPreparation in
                try autoreleasepool {
                    try overlay.withContext {
                        try self.prepareBatchReview(db, overlay: overlay, params: params, caller: caller, command: command,
                                                    digest: digest, expectedGeneration: expectedGeneration)
                    }
                }
            }
            let plan: PreparedBatchReview
            switch prepared {
            case .replay(let output): return output
            case .publish(let publication): plan = publication
            }
            try batchReviewPreparedProbe?()
            let admissionUntil = min(retryUntil, ProcessInfo.processInfo.systemUptime + 2)
            repeat {
                let outcome = try withBatchReviewWriter(admission:admission, command:command, caller:caller) { db, deadline in
                    try self.requireNamedStoreRoot()
                    return try deadline.transaction(db) { () -> JSON? in
                        let current = try observer.inDatabase { try Int64.fetchOne($0, sql: "PRAGMA main.data_version") }
                        guard current == plan.version else { return nil }
                        for (path, identity) in plan.objects {
                            try deadline.check()
                            guard (try? self.managedIdentity(path)) == identity else { return nil }
                        }
                        for capture in plan.captures {
                            let current = try self.captureObservation(capture.record, check: deadline.check)
                            guard current == capture.observation else { return nil }
                        }
                        for publication in plan.publications { try publication.apply(db, deadline: deadline) }
                        let sequence = Int(db.lastInsertedRowID) // the final batch_reviewed event
                        let cursor = try self.cursor(db, caller: caller, scope: plan.cursorScope, sequence: sequence)
                        let cursorField = try jsonString(["event_cursor":cursor]).dropFirst()
                        let receipt = "\(encodedCommand),\"data\":\(plan.encodedData),\(cursorField)"
                        try self.executeStoreStatement(db, sql: "INSERT INTO commands(principal,command_id,digest,result) VALUES (?,?,?,?)",
                                                       arguments: [caller.principal, command, digest, receipt])
                        return ["command_id": command, "data": plan.data, "event_cursor": cursor]
                    }
                }
                if let admitted = outcome {
                    if let output = admitted { return output }
                    break
                }
                if ProcessInfo.processInfo.systemUptime < admissionUntil { Thread.sleep(forTimeInterval: 0.015) }
            } while ProcessInfo.processInfo.systemUptime < admissionUntil
            if ProcessInfo.processInfo.systemUptime >= retryUntil { break }
        }
        throw CoreError("BATCH_REVIEW_RETRY", "The batch could not publish within one bounded writer turn. Retry its original command ID. No verdict changed.",
                        details: ["retryable": true, "command_outcome": "not_committed"])
    }

    private func withBatchReviewWriter<T>(admission: BatchReviewAdmission, command: String, caller: Caller,
                                          _ apply: (Database, MaintenanceDeadline) throws -> T) throws -> T? {
        let label = "batch_review_record_apply"
        switch admission {
        case .ordinary:
            return try withMaintenanceGateAndWriter(label:label) {db, _, deadline in try apply(db,deadline)}
        case .backupQueueHead:
            return try backupWrites.withQueuedHeadAccess(command:command,caller:caller) {
                try ArchiveStorageGate.withMaintenanceAccess(root:root,work:label) {_,deadline in
                    try dbQueue.tryMaintenanceWrite(label:label,deadline:deadline,apply)
                } ?? nil
            }
        }
    }

    private func prepareBatchReview(_ db: Database, overlay: BatchReviewOverlay, params: JSON, caller: Caller,
                                    command: String, digest: String, expectedGeneration: String?) throws -> BatchReviewPreparation {
        // Clear the previous attempt outside the snapshot. It is private to
        // this operation and never visible to another request.
        try db.execute(sql: "DELETE FROM temp.review_records; DELETE FROM temp.review_events; DELETE FROM temp.review_metadata;")
        var prepared: BatchReviewPreparation?
        try withValidatedDomainTransaction(db) {
            guard let version = try Int64.fetchOne(db, sql: "PRAGMA main.data_version"),
                  try self.storeString(db, sql:"SELECT value FROM main.metadata WHERE key='incarnation'") == self.incarnation else {
                throw StoreRecovery.required("batch_review_snapshot_unavailable")
            }
            try self.worker(caller)
            let project = try self.scope(db, params, caller)
            if let expectedGeneration {
                _ = try self.backupWriteAuthorization(db, params: params, caller: caller, expectedGeneration: expectedGeneration)
            }
            try self.requirePendingCommandIntent(db, command: command, digest: digest, caller: caller)
            if let row = try self.storeRow(db, sql: "SELECT digest,result FROM commands WHERE principal=? AND command_id=?",
                                           arguments: [caller.principal, command]) {
                guard row["digest"] as String == digest else { throw CoreError("IDEMPOTENCY_CONFLICT", "This command ID was already used with different input.") }
                var output = jsonObject(row["result"])
                if Self.isPrunedResult(output) { throw Self.expiredCommandError(command) }
                output["replayed"] = true
                prepared = .replay(output)
                return .rollback
            }
            let before = try self.currentTriageMemberships(db, project: project)
            var data = try self.batchWork(db, params, caller, BatchReviewOverlay.method)
            data["triage_effect"] = try self.triageCommandEffect(db, before: before, project: project, method: BatchReviewOverlay.method)
            let publications: [PreparedBatchReview.Publication] = [
                try .init(db, reading: "SELECT id,project_id,type,revision,data FROM temp.review_records ORDER BY rid",
                    writing: "INSERT INTO records(id,project_id,type,revision,data) VALUES (?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET project_id=excluded.project_id,type=excluded.type,revision=excluded.revision,data=excluded.data"),
                try .init(db, reading: "SELECT key,value FROM temp.review_metadata ORDER BY key",
                    writing: "INSERT INTO metadata(key,value) VALUES (?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value"),
                try .init(db, reading: "SELECT id,project_id,entity_id,actor,kind,occurred_at,data FROM temp.review_events ORDER BY offset",
                    writing: "INSERT INTO events(id,project_id,entity_id,actor,kind,occurred_at,data) VALUES (?,?,?,?,?,?,?)"),
            ]
            prepared = .publish(.init(version: version, data: data, encodedData: try jsonString(self.redactBatchClaims(data)),
                                      cursorScope: try self.authorizationScope(db, caller), publications: publications,
                                      objects: overlay.objects, captures: Array(overlay.captures.values)))
            // Complete reference validation runs on this final overlay, then
            // COMMIT ends only the private TEMP transaction.
            return .commit
        }
        guard let prepared else { throw StoreRecovery.required("batch_review_preparation_missing") }
        return prepared
    }
}
