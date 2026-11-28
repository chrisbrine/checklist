import ChecklistFileAccess
import Foundation
import GRDB
import SQLite3

/// TEMP triggers publish byte-exact changes through SQLite's virtual-table
/// transaction callbacks. The health reader takes an immutable committed view.
final class WorkHealthPreparationChanges: @unchecked Sendable {
    struct Change: Hashable {
        let id: Data
        let type: Data
        let project: Data
        let task: Data

        fileprivate var byteCount: Int { id.count + type.count + project.count + task.count }

        fileprivate var validIdentityBytes: Bool {
            [id, type, project, task].allSatisfy { value in
                guard let text = String(data:value,encoding:.utf8) else { return false }
                return Data(text.utf8) == value
            }
        }
    }

    struct InstallationStep {
        let object: String
        let sql: String
    }

    struct Snapshot {
        let revision: UInt64
        let changes: [Change]

        func validatedChanges() -> [Change]? {
            changes.allSatisfy(\.validIdentityBytes) ? changes : nil
        }
    }

    private struct Committed {
        var rows: [Change] = []
        var seen: Set<Change> = []
        var bytes = 0
        var refused = false
    }

    private struct Savepoint {
        var count = 0
        var bytes = 0
        var refused = false
        var touched = false
    }

    private struct Pending {
        let observation: UInt64
        var rows: [Change] = []
        var seen: Set<Change> = []
        var state = Savepoint()
        var savepoints: [Int32: Savepoint] = [:]

        mutating func rollback(to index: Int32) {
            let target = savepoints[index] ?? Savepoint()
            for row in rows.dropFirst(target.count) { seen.remove(row) }
            rows.removeLast(rows.count - target.count)
            state = target
            savepoints = savepoints.filter { $0.key <= index }
        }
    }

    private enum TransactionEvent: Int32 {
        case begin = 1, commit, rollback, savepoint, release, rollbackTo
    }

    let name = "work_health_changes_" + UUID().uuidString.replacingOccurrences(of:"-",with:"")
    private let activityLock = NSLock()
    private var active = false
    private var suspended = false
    private var observation: UInt64 = 0
    private var revision: UInt64 = 0
    private var committed = Committed()
    private var pending: Pending?
    // Schema registration is confined to the connection during router startup.
    private var registered = false
    private var activityFunction: String { name + "_capturing" }
    private var moduleName: String { name + "_module" }
    var isCapturing: Bool { activityLock.withLock { active && !suspended } }
    var revisionMarker: UInt64 { activityLock.withLock { revision } }

    private static let rowLimit = 4096
    private static let byteLimit = 1024 * 1024
    private static let families = ["task", "attempt", "project", "group", "status", "tag"]
    private var familySQL: String { Self.families.map {"CAST('\($0)' AS BLOB)"}.joined(separator:",") }

    var installationSteps: [InstallationStep] {
        // BEFORE triggers see displaced rows even with recursive triggers off.
        let prior = capture("SELECT id AS source_id,type AS source_type,project_id AS source_project,data AS source_data FROM main.records WHERE id=NEW.id AND CAST(type AS BLOB) IN (\(familySQL))")
        let inserted = capture(source("NEW"))
        let active = "\(activityFunction)()"
        return [
            .init(object:name,sql:"CREATE VIRTUAL TABLE IF NOT EXISTS temp.\(name) USING \(moduleName)"),
            .init(object:name+"_insert",sql:"CREATE TEMP TRIGGER IF NOT EXISTS \(name)_insert BEFORE INSERT ON main.records WHEN \(active) BEGIN \(prior) \(inserted) END"),
            .init(object:name+"_update_conflict",sql:"CREATE TEMP TRIGGER IF NOT EXISTS \(name)_update_conflict BEFORE UPDATE ON main.records WHEN \(active) AND (typeof(OLD.id)!=typeof(NEW.id) OR CAST(OLD.id AS BLOB) IS NOT CAST(NEW.id AS BLOB)) BEGIN \(prior) END"),
            .init(object:name+"_update",sql:"CREATE TEMP TRIGGER IF NOT EXISTS \(name)_update AFTER UPDATE ON main.records WHEN \(active) BEGIN \(capture(source("OLD"))) \(inserted) END"),
            .init(object:name+"_delete",sql:"CREATE TEMP TRIGGER IF NOT EXISTS \(name)_delete AFTER DELETE ON main.records WHEN \(active) BEGIN \(capture(source("OLD"))) END")
        ]
    }

    func installSchema(_ db: Database) throws {
        for step in installationSteps { try prepareStep(db,step) }
    }

    func prepareStep(_ db: Database, _ step: InstallationStep, deadline: MaintenanceDeadline? = nil) throws {
        try deadline?.check()
        if !registered {
            let context = Unmanaged.passRetained(self).toOpaque()
            let code = moduleName.withCString { module in
                checklist_register_health_observation(db.sqliteConnection,module,context,{ context, event, index in
                    guard let context,let event = TransactionEvent(rawValue:event) else { return }
                    Unmanaged<WorkHealthPreparationChanges>.fromOpaque(context).takeUnretainedValue().transaction(event,index:index)
                },{ context, columns in
                    guard let context,let columns else { return }
                    Unmanaged<WorkHealthPreparationChanges>.fromOpaque(context).takeUnretainedValue().append(columns)
                },{ context in
                    if let context { Unmanaged<WorkHealthPreparationChanges>.fromOpaque(context).release() }
                })
            }
            guard code == SQLITE_OK else {
                throw CoreError("WORK_HEALTH_JOURNAL_UNAVAILABLE","Could not register the work health observation table.")
            }
            db.add(function: DatabaseFunction(activityFunction, argumentCount: 0) { [self] _ in isCapturing })
            registered = true
        }
        try db.execute(sql:step.sql)
    }

    /// Retire the previous observation on the maintenance worker, before it
    /// asks for the writer. An in-flight older transaction cannot publish here.
    func reset() {
        let retired = activityLock.withLock {
            active = false
            observation &+= 1
            revision &+= 1
            let retired = committed
            committed = Committed()
            return retired
        }
        withExtendedLifetime(retired) {}
    }

    /// The sole SQLite read in prepare and the apply fence. Inside a deferred
    /// transaction this PRAGMA opens the main WAL snapshot, so a later commit
    /// by another connection prevents a stale read-to-write upgrade.
    func dataVersion(_ db: Database) throws -> Int64? {
        try Int64.fetchOne(db.cachedStatement(sql:"PRAGMA main.data_version"))
    }

    func arm() { activityLock.withLock { active = true } }
    func stop() { activityLock.withLock { active = false } }

    func withoutCapture<T>(_ body: () throws -> T) rethrows -> T {
        let previous = activityLock.withLock {
            let previous = suspended
            suspended = true
            return previous
        }
        defer { activityLock.withLock { suspended = previous } }
        return try body()
    }

    func snapshot() -> Snapshot? {
        activityLock.withLock {
            guard !committed.refused else { return nil }
            return Snapshot(revision:revision,changes:committed.rows)
        }
    }

    private func transaction(_ event: TransactionEvent,index: Int32) {
        activityLock.withLock {
            switch event {
            case .begin:
                pending = Pending(observation:observation)
            case .commit:
                guard let current = pending else { return }
                pending = nil
                guard active,current.observation == observation,current.state.touched else { return }
                committed.rows.append(contentsOf:current.rows)
                committed.seen.formUnion(current.seen)
                committed.bytes += current.state.bytes
                committed.refused = current.state.refused
                revision &+= 1
            case .rollback:
                pending = nil
            case .savepoint:
                if let state = pending?.state,pending?.savepoints[index] == nil {
                    pending?.savepoints[index] = state
                }
            case .release:
                if let savepoints = pending?.savepoints {
                    pending?.savepoints = savepoints.filter { $0.key < index }
                }
            case .rollbackTo:
                pending?.rollback(to:index)
            }
        }
    }

    private func append(_ columns: UnsafePointer<OpaquePointer?>) {
        activityLock.withLock {
            guard active,!suspended,pending?.observation == observation,!committed.refused,
                  pending?.state.refused == false else { return }
            pending?.state.touched = true
            guard sqlite3_value_int(columns[4]) == 1 else { pending?.state.refused = true;return }
            var bytes = 0
            for index in 0..<4 {
                bytes += Int(sqlite3_value_bytes(columns[index]))
                if bytes > Self.byteLimit { pending?.state.refused = true;return }
            }
            func value(_ index: Int) -> Data {
                guard let raw = sqlite3_value_blob(columns[index]) else { return Data() }
                return Data(bytes:raw,count:Int(sqlite3_value_bytes(columns[index])))
            }
            let row = Change(id:value(0),type:value(1),project:value(2),task:value(3))
            guard let pendingCount = pending?.state.count,let pendingBytes = pending?.state.bytes else { return }
            guard !committed.seen.contains(row),pending?.seen.contains(row) != true else { return }
            guard committed.rows.count + pendingCount < Self.rowLimit,
                  committed.bytes + pendingBytes + bytes <= Self.byteLimit else { pending?.state.refused = true;return }
            pending?.rows.append(row)
            pending?.seen.insert(row)
            pending?.state.count += 1
            pending?.state.bytes += bytes
        }
    }

    // Raw SQLite fixtures exercise the in-transaction view and interrupted
    // schema setup. Production uses installSchema, reset, arm and snapshot.
    var retainedUnitCount: Int {
        activityLock.withLock { committed.rows.count + (pending?.rows.count ?? 0) }
    }

    func startIfPrepared(_ db: Database, deadline: MaintenanceDeadline? = nil) throws -> Int64? {
        for step in installationSteps {
            guard try Bool.fetchOne(db,sql:"SELECT EXISTS(SELECT 1 FROM temp.sqlite_schema WHERE name=?)",
                                   arguments:[step.object]) == true else { return nil }
        }
        try deadline?.check()
        guard let version = try dataVersion(db) else { return nil }
        reset()
        arm()
        return version
    }

    func start(_ db: Database) throws -> Int64 {
        if let version = try startIfPrepared(db) { return version }
        return try install(db)
    }

    func install(_ db: Database) throws -> Int64 {
        try installSchema(db)
        guard let version = try startIfPrepared(db) else {
            throw CoreError("WORK_HEALTH_JOURNAL_UNAVAILABLE","Could not start work health observation.")
        }
        return version
    }

    func read(_ db: Database,version: Int64) throws -> [Change]? {
        try readSnapshot(db,version:version,previous:nil)?.changes
    }

    func readSnapshot(_ db: Database,version: Int64,previous: Snapshot?) throws -> Snapshot? {
        guard try dataVersion(db) == version else { return nil }
        let result: Snapshot? = activityLock.withLock {
            guard !committed.refused,pending?.state.refused != true else { return nil }
            let rows = pending.map { committed.rows + $0.rows } ?? committed.rows
            return Snapshot(revision:revision,changes:rows)
        }
        guard let result,result.validatedChanges() != nil else { return nil }
        return result
    }

    private func source(_ row: String) -> String {
        "SELECT \(row).id AS source_id,\(row).type AS source_type,\(row).project_id AS source_project,\(row).data AS source_data WHERE CAST(\(row).type AS BLOB) IN (\(familySQL))"
    }

    private func capture(_ source: String) -> String {
        // Every JSON call sees a valid object, including for malformed input.
        // SQL identifiers stay length-aware BLOBs. Refuse a JSON task identity
        // containing a NUL escape before relying on scalar extraction; the
        // multi-path result keeps its quoted JSON representation for this check.
        // NULL project/task metadata uses empty bytes.
        let safe = """
            SELECT *,CASE WHEN typeof(source_data)='text' AND json_valid(source_data)
                THEN CASE WHEN json_type(source_data)='object' THEN source_data ELSE '{}' END
                ELSE '{}' END AS payload,
                CASE WHEN typeof(source_data)='text' AND json_valid(source_data)
                THEN json_type(source_data)='object' ELSE 0 END AS valid_json
            FROM (\(source))
            """
        let candidate = """
            SELECT CAST(source_id AS BLOB) AS id,CAST(source_type AS BLOB) AS type,
                CASE WHEN source_project IS NULL THEN X'' ELSE CAST(source_project AS BLOB) END AS project,
                CASE WHEN json_type(payload,'$.task_id')='text' THEN CAST(json_extract(payload,'$.task_id') AS BLOB) ELSE X'' END AS task,
                COALESCE(typeof(source_id)='text' AND length(CAST(source_id AS BLOB))>0 AND typeof(source_type)='text'
                    AND (source_project IS NULL OR (typeof(source_project)='text' AND length(CAST(source_project AS BLOB))>0))
                    AND valid_json AND CASE WHEN json_type(payload,'$.task_id') IS NULL OR json_type(payload,'$.task_id')='null' THEN 1
                        WHEN json_type(payload,'$.task_id')='text' THEN length(CAST(json_extract(payload,'$.task_id') AS BLOB))>0 ELSE 0 END
                    AND instr(CAST(json_extract(payload,'$.task_id','$.task_id') AS BLOB),X'5c7530303030')=0
                    AND (SELECT COUNT(*) FROM json_each(payload) WHERE CAST(key AS BLOB)=CAST('task_id' AS BLOB))<=1,0) AS valid
            FROM (\(safe))
            """
        return """
            INSERT INTO \(name)(id,type,project,task,valid)
                SELECT c.id,c.type,c.project,c.task,c.valid FROM (\(candidate)) c;
            """
    }

    func remove(_ db: Database) throws {
        reset()
        for step in installationSteps.dropFirst().reversed() {
            try db.execute(sql:"DROP TRIGGER IF EXISTS temp.\(step.object)")
        }
        try db.execute(sql:"DROP TABLE IF EXISTS temp.\(name)")
    }
}
