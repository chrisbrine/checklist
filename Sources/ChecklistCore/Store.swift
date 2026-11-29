import ChecklistContracts
import Foundation
import ChecklistProviders
import GRDB
import CryptoKit

/// Synchronous entry points may run concurrently. GRDB serializes writer-owned
/// state; pure reads use connection-local frames and internally locked caches.
/// Preparation and maintenance deadline state have their own locks below, while
/// cleanup preparation is serialized by ticketCleanupMaintenanceLock. This
/// unchecked conformance relies on those boundaries, not compiler isolation.
/// Command lifecycle callbacks belong to the service coordinator, not this object.
public final class CommandRouter: @unchecked Sendable {
    let epicReferenceIndex = EpicReferenceIndex()
    let fixtureOmitsEpicReferenceIndex: Bool
    let readSnapshotCache = ReadSnapshotCache()
    let nativeReplyListenerHolder = NativeReplyListenerStatusHolder()
    /// Component fixtures may prepare immutable validation metadata and SQL.
    /// Nil keeps the production catalog and statement execution paths.
    var fixtureValidationCatalog: ((Caller, Bool) -> [JSON])?
    var fixtureStoreStatement: ((Database, String, StatementArguments) throws -> Void)?
    var fixtureStoreRows: ((Database, String, StatementArguments) throws -> [Row])?
    let dbQueue: any TransactionStorage
    let readerPool: ReadOnlyDatabasePool
    var readers: DatabasePool? {readerPool.current}
    let cursorKey: SymmetricKey
    var workHealthScanPosition: Int64 = 0
    let workHealthPreparationLock = NSLock()
    let workHealthChangeJournal = WorkHealthPreparationChanges()
    private(set) var workHealthObservationSetupFailure: String?
    /// Owned-test seam at the expensive work-health read boundary.
    var workHealthPreparationProbe: (@Sendable () throws -> Void)?
    private let preparationLock = NSLock()
    let root: URL
    let allowsLegacyOrchestratorAnswers: Bool
    private let gateFiles: StorageObjectFiles
    private var walCheckpoint: WALCheckpointLane?
    let managedCapturePaths: [Data:String]
    let incarnation: String
    /// Registration provenance must bind to this store lifetime, including after restore.
    public var storeIncarnation: String { incarnation }
    let providerPlugins: ProviderPluginRegistry
    let cliCommand: String
    let serviceLease: StorageServiceLease?
    let storageAdmission = StorageAdmission()
    let backupWrites = BackupWriteQueue()
    let managedOriginalAvailability = ManagedOriginalAvailability()
    let automaticBackupRetentionLock = NSLock()
    var qualificationBackupPruneListedURL: ((URL,URL) -> URL)? // Test-only URL spelling seam; nil keeps filesystem enumeration.
    var automaticBackupRetentionTrashRoot: URL? // Owned fixture directory only; nil uses the production Trash.
    var ticketCleanupTrashRoot: URL? // Owned fixture seam; nil uses the same-volume production Trash.
    /// Owned-test seam after the read-only deletion plan, before writer acquisition.
    var mediaRoundDeletionGraphProbe: (@Sendable () throws -> Void)?
    var mediaRoundDeletionWriterProbe: (@Sendable (String,TimeInterval,Bool) -> Void)?
    var mediaRoundDeletionPreparationProbe: (@Sendable () throws -> Void)?
    /// Owned-test seam after a selected-file intake preview has read its sources.
    var mediaIntakePreviewPreparationProbe: (@Sendable (PreparedMediaCommand) throws -> Void)?
    /// Writer-confined, command-local preparation ownership. Import housekeeping
    /// waits until these snapshots finish; ordinary domain writes remain fenced.
    var mediaRoundDeletionPreparations: [Data:Set<String>] = [:]
    let commandOperations = CommandOperations()
    let workClaimRecordChanges = WorkClaimRecordChanges()
    // Per-command/transaction state, accessed only on the sole writer connection.
    private var writerTaskReferenceFrame: TaskReferenceFrame?
    var taskReferenceFrame: TaskReferenceFrame? {
        get {
            if let overlay = BatchReviewOverlay.current, overlay.router === self { return overlay.references }
            return writerTaskReferenceFrame
        }
        set {
            if let overlay = BatchReviewOverlay.current, overlay.router === self { overlay.references = newValue }
            else { writerTaskReferenceFrame = newValue }
        }
    }
    /// Owned-test seam after the verdict overlay has released its read snapshot.
    var batchReviewPreparedProbe: (() throws -> Void)?
    var managedAttachmentPreparation: ManagedAttachmentPreparation?
    var managedImportRecoveryFailures: [Data:Int] = [:]
    var managedImportMaintenanceAfterRow: Int64 = 0
    var managedImportStageReferences: ManagedImportStageReferences?
    var storageMaintenanceFallbackFailures = 0
    // Deadlines are also observed outside the writer by the maintenance planner.
    private let maintenanceStateLock = NSLock()
    private var routineRetry: Date?
    private var cleanupRetry: Date?
    private var cleanupYield: Date?
    var ticketCleanupLifecycleTurn = true // Serialized maintenance lane only.
    // Owned only by the serialized maintenance lane; a restart starts every project level.
    var ticketCleanupProjectTurns: [String:Int] = [:]
    var ticketCleanupTurnCount = 0
    var ticketCleanupByteNewestTurns: [String:Bool] = [:]
    private var cleanupFailure: String?
    var storageMaintenanceRetryAt: Date? {
        get {maintenanceStateLock.withLock {routineRetry}}
        set {maintenanceStateLock.withLock {routineRetry = newValue}}
    }
    var ticketCleanupRetryAt: Date? {
        get {maintenanceStateLock.withLock {cleanupRetry}}
        set {maintenanceStateLock.withLock {cleanupRetry = newValue}}
    }
    var ticketCleanupYieldAt: Date? {
        get {maintenanceStateLock.withLock {cleanupYield}}
        set {maintenanceStateLock.withLock {cleanupYield = newValue}}
    }
    var ticketCleanupFailure: String? {
        get {maintenanceStateLock.withLock {cleanupFailure}}
        set {maintenanceStateLock.withLock {cleanupFailure = newValue}}
    }
    // Owned only by the serialized maintenance lane; retries a failed startup pool.
    var ticketCleanupReaders: DatabasePool?
    var ticketCleanupNeedsReader = false
    var ticketCleanupPreparingProject: String?
    let ticketCleanupMaintenanceLock = NSLock()
    // CL-344: one archive cleanup scan journal on the writer at a time; tests may observe the scan.
    let archiveCleanupScanLock = NSLock()
    var archiveCleanupScanObserver: (() -> Void)?
    // One command's prepared files (CL-71) and the captures it created (CL-70). Set and
    // cleared inside the serialized writer; preparation itself never reads them.
    private var preparationStorage = CommandPreparation()
    var commandPreparation: CommandPreparation {
        get {
            if let overlay = BatchReviewOverlay.current, overlay.router === self { return overlay.files }
            return preparationLock.withLock { preparationStorage }
        }
        set { preparationLock.lock(); preparationStorage = newValue; preparationLock.unlock() }
    }
    var inlineSourceCaptures: [PendingSourceCapture] = []
    var consumedSourceCaptures: Set<String> = []
    var exportPublications: [ExportPublication] = []
    /// Internal phase observer for explicit owned-copy memory qualification.
    nonisolated(unsafe) static var qualificationStartupObserve: ((String) -> Void)?
    /// Tests only: open the router without its read-only pool, as when the pool cannot open.
    nonisolated(unsafe) static var disableReaderPoolForTesting = false
    public convenience init(root: URL, serviceLease: StorageServiceLease? = nil, cliCommand: String = "/Applications/Checklist.app/Contents/MacOS/checklist", providerPlugins: ProviderPluginRegistry = .bundled, automaticBackupRetentionTrashRoot: URL? = nil) throws {
        try self.init(root:root,serviceLease:serviceLease,cliCommand:cliCommand,providerPlugins:providerPlugins,
                      automaticBackupRetentionTrashRoot:automaticBackupRetentionTrashRoot,fixtureTrackEpicReferences:true)
    }
    package convenience init(root: URL, serviceLease: StorageServiceLease, cliCommand: String, openingCheck: StoreOpeningCheck?) throws {
        try self.init(root: root, serviceLease: serviceLease, cliCommand: cliCommand, providerPlugins: .bundled,
                      automaticBackupRetentionTrashRoot: nil, fixtureTrackEpicReferences: true, openingCheck: openingCheck)
    }
    /// CL-363: a test-support statement about a store that the caller cloned from a published
    /// template a moment ago, into a folder that had fresh scaffolding only. No product code
    /// makes one. The startup then leaves out work that changes nothing for such a store:
    /// the read-only schema preflight (the caller wrote `identity` to the database and to the
    /// receipt file). A clone that the caller found `empty` omits the three sweeps of pending
    /// captures, exports and imports. For a nonempty clone, those crash-recovery sweeps
    /// still run. The service schedules routine maintenance after storage opens.
    struct FixtureFreshStore {
        let identity: StoreIdentityReceipt
        let empty: Bool
    }
    /// Disposable component fixtures may omit the derived deletion proof only.
    /// Production, storage, durability and deletion tests keep the public default.
    init(root: URL, serviceLease: StorageServiceLease?, cliCommand: String, providerPlugins: ProviderPluginRegistry,
         automaticBackupRetentionTrashRoot: URL?, fixtureTrackEpicReferences: Bool, fixtureFreshStore: FixtureFreshStore? = nil,
         openingCheck: StoreOpeningCheck? = nil) throws {
        self.fixtureOmitsEpicReferenceIndex = !fixtureTrackEpicReferences
        let root = StoreDirectory.anchoredRoot(root)
        self.root = root
        self.allowsLegacyOrchestratorAnswers = openingCheck == nil
        self.serviceLease = serviceLease
        self.cliCommand = cliCommand
        self.providerPlugins = providerPlugins
        self.automaticBackupRetentionTrashRoot = automaticBackupRetentionTrashRoot
        let opened: StorageBootstrap.Opened
        do { opened = try StorageBootstrap.open(root:root,serviceLease:serviceLease,knownCurrentIdentity:fixtureFreshStore?.identity,openingCheck:openingCheck,prepareDatabase:{ Self.installTicketSearchFunctions($0) }) }
        catch let refusal as StoreOpeningCheck.Refusal { throw refusal }
        catch { StoreRecovery.recordFailure(root:root,error:error);throw error }
        Self.qualificationStartupObserve?("bootstrap_end")
        let gateFiles = try StorageObjectFiles(root:root,pinRootForGates:true)
        self.gateFiles = gateFiles
        let storage = GRDBTransactionAdapter(queue: opened.queue)
        self.managedCapturePaths = try storage.read { try ManagedPathRelocation.captureBindings($0, root: root) }
        Self.qualificationStartupObserve?("capture_bindings_end")
        self.dbQueue = storage
        self.incarnation = opened.incarnation
        self.cursorKey = (try? ArchiveStorageGate.withExclusive(root: root,files:gateFiles) { _ in try storage.write { db in try SealedCursor.storeKey(db) } }) ?? SymmetricKey(size: .bits256)
        self.readerPool = ReadOnlyDatabasePool(root:root)
        // Authority reconciliation must commit even when unrelated maintenance is broken.
        do {
            try commandOperations.restoreAdmissions(root:root,incarnation:incarnation) {try self.validateOperationRecord($0,id:$1)}
            try ArchiveStorageGate.withExclusive(root: root,files:gateFiles) { _ in
                try dbQueue.write { db in
                    try self.interruptSourceExecutionsAfterRestart(db)
                    try self.recoverCommandOperations(db)
                }
            }
            for id in commandOperations.stagedAdmissionIDs {commandOperations.retireAdmission(id,root:root)}
        } catch {
            throw CoreError("RECOVERY_REQUIRED", "Cannot establish source-process restart fences. Preserve the store and reconcile recovery before work resumes.")
        }
        Self.qualificationStartupObserve?("recovery_end")
        try storageAdmission.openAfterBootstrap()
        do {
            let startupLease = try storageAdmission.acquire()
            defer { startupLease.finish() }
            try ArchiveStorageGate.withExclusive(root: root,files:gateFiles) { _ in
                dbQueue.writeWithoutTransaction { db in
                    if fixtureFreshStore?.empty != true {
                        // CL-70: files left by commands that never committed, before any new command.
                        try? self.sweepPendingSourceCaptures(db)
                        try? self.sweepPendingExports(db)
                    }
                    Self.qualificationStartupObserve?("pending_files_end")
                    if fixtureFreshStore?.empty != true { try? self.sweepAbandonedManagedImports(db) }
                    Self.qualificationStartupObserve?("abandoned_imports_end")
                    self.managedImportStageReferences = try? ManagedImportStageReferences(db)
                }
            }
        } catch {
            storageMaintenanceFallbackFailures = 2
            storageMaintenanceRetryAt = Date().addingTimeInterval(60)
        }
        if fixtureTrackEpicReferences { try dbQueue.writeWithoutTransaction { try epicReferenceIndex.install($0) } }
        try backupWrites.restore(root:root,incarnation:incarnation,admission:storageAdmission)
        // TEMP capture definitions are connection-local and installed before
        // the router accepts commands. A failed advisory setup leaves ordinary
        // storage available and is reported by the health worker.
        do { try opened.queue.writeWithoutTransaction { try workHealthChangeJournal.installSchema($0) } }
        catch { workHealthObservationSetupFailure = error.localizedDescription }
        opened.queue.add(transactionObserver:workClaimRecordChanges)
        if let serviceLease, let checkpoint = try? WALCheckpointLane(files:gateFiles,incarnation:incarnation,
                                                                   admission:storageAdmission,serviceLease:serviceLease),
           dbQueue.writeWithoutTransaction(work:"sqlite_checkpoint_lane_setup", { checkpoint.install(on:$0) }) {
            walCheckpoint = checkpoint
            checkpoint.request()
        }
        backupWrites.resume(router:self)
    }
    static let canonicalRecordColumns = "id,project_id,type,revision,data,CAST(id AS BLOB) AS _envelope_id_bytes,CAST(project_id AS BLOB) AS _envelope_project_id_bytes,CAST(type AS BLOB) AS _envelope_type_bytes,CAST(data AS BLOB) AS _envelope_data_bytes"
    // CASE guards every JSON operation. A foreign malformed payload is never
    // decoded/evaluated merely because SQL chooses another predicate order.
    static let sessionProjectCandidate = """
        (project_id = CAST(? AS TEXT) OR CASE WHEN json_valid(data) THEN
            CASE WHEN json_type(data,'$.project_ids')='array' THEN
                EXISTS(SELECT 1 FROM json_each(data,'$.project_ids') grant_project
                       WHERE grant_project.type='text' AND grant_project.value = CAST(? AS TEXT) COLLATE BINARY)
            ELSE 0 END ELSE 0 END)
        """
    func record(_ db: Database, _ id: String, type: String? = nil) throws -> JSON {
        var query = "SELECT " + Self.canonicalRecordColumns + " FROM records WHERE id = CAST(? AS TEXT)" + (type == nil ? "" : " AND type = CAST(? AS TEXT)")
        if type.map(MediaRoundDeletionGraph.mayOwn) ?? true {query += " AND " + MediaRoundDeletionGraph.visibleSQL()}
        let arguments = type.map { StatementArguments([Data(id.utf8), Data($0.utf8)]) } ?? StatementArguments([Data(id.utf8)])
        let values = try readSnapshotCache.records(db,key:["record",id,type]) {try self.fetchStoreRows(db,sql:query,arguments:arguments)}
        guard let value = values.first else { throw CoreError("NOT_FOUND", "This record is not available.") }
        return value
    }
    func records(_ db: Database, type: String, project: String? = nil) throws -> [JSON] {
        // Media preparation shadows records with a TEMP view without the scope index.
        let sparseGlobalFamily = project == nil && ["project", "source_execution"].contains(type)
            && !Self.hasRecordOverlay(db)
        var query = "SELECT " + Self.canonicalRecordColumns + " FROM records WHERE " + (sparseGlobalFamily
            ? "rowid IN (\(Self.globalFamilyRowIDs))"
            : "type = CAST(? AS TEXT)")
        var arguments: [DatabaseValueConvertible] = [Data(type.utf8)]
        if MediaRoundDeletionGraph.mayOwn(type) {query += " AND " + MediaRoundDeletionGraph.visibleSQL()}
        if let project {
            if type == "session" { query += " AND " + Self.sessionProjectCandidate; arguments += [Data(project.utf8),Data(project.utf8)] }
            else { query += " AND project_id = CAST(? AS TEXT)"; arguments.append(Data(project.utf8)) }
        }
        var values = try readSnapshotCache.records(db,key:["records",type,project]) {
            try self.fetchStoreRows(db,sql:query + " ORDER BY rowid",arguments:StatementArguments(arguments))
        }
        if type == "session",let project,let orchestrator = try orchestratorSession(db,project) {values.append(orchestrator)}
        return values
    }
    // The scope index starts with project_id. Seek to each next project_id and
    // look up rows of the requested type by (project_id,type).
    // The final NULL also searches any legacy row with a NULL scope.
    private static let globalFamilyRowIDs = """
        WITH RECURSIVE scopes(project_id) AS (
            SELECT min(project_id) FROM records INDEXED BY records_scope WHERE project_id IS NOT NULL
            UNION ALL
            SELECT (SELECT min(project_id) FROM records INDEXED BY records_scope WHERE project_id > scopes.project_id)
            FROM scopes WHERE scopes.project_id IS NOT NULL
        )
        SELECT records.rowid FROM scopes CROSS JOIN records INDEXED BY records_scope
        WHERE records.project_id IS scopes.project_id AND records.type = CAST(? AS TEXT)
        """
    /// A pure read runs on a read-only connection; a write there asks for the writer path.
    static func hasRecordOverlay(_ db: Database) -> Bool {
        [MediaPreparationOverlay.label, BatchReviewOverlay.label].contains(db.configuration.label)
    }

    func requireWriter(_ db: Database) throws {
        // Preparation overlays write only TEMP rows on their read-only connection.
        if db.configuration.readonly && !Self.hasRecordOverlay(db) { throw CoreError("WRITER_REQUIRED", "This read needs the writer path.") }
    }
    func save(_ db: Database, _ value: JSON, type: String) throws {
        try requireWriter(db)
        let incoming = try GRDBRecordEnvelopeAdapter.incoming(value,type:type)
        guard case .text(let id) = incoming.id else { throw GRDBRecordEnvelopeAdapter.failure(EnvelopeFailure(.jsonIdentity)) }
        // `id` is the primary key, so the first row is the only row (the former fetchOne).
        let previous = try fetchStoreRows(db,sql:"SELECT " + Self.canonicalRecordColumns + " FROM records WHERE id = CAST(? AS TEXT)",arguments:[Data(id.utf8)]).first
        let envelope = try GRDBRecordEnvelopeAdapter.compareSave(incoming:incoming,previous:previous)
        guard case .text(let raw) = incoming.data else { throw GRDBRecordEnvelopeAdapter.failure(EnvelopeFailure(.sqlData)) }
        let referenceWrite = try prepareTaskReferenceWrite(db,previous:previous,next:envelope)
        if Self.hasRecordOverlay(db) {
            // The overlay view takes plain INSERT/UPDATE (a view cannot UPSERT); same effect.
            if previous == nil {
                try db.execute(sql:"INSERT INTO records(id,project_id,type,revision,data) VALUES (CAST(? AS TEXT),CAST(? AS TEXT),CAST(? AS TEXT),?,CAST(? AS TEXT))",arguments:[Data(envelope.id.utf8),envelope.projectID.map { Data($0.utf8) },Data(envelope.type.utf8),envelope.revision,Data(raw.utf8)])
            } else {
                try db.execute(sql:"UPDATE records SET project_id=CAST(? AS TEXT),type=CAST(? AS TEXT),revision=?,data=CAST(? AS TEXT) WHERE id=CAST(? AS TEXT)",arguments:[envelope.projectID.map { Data($0.utf8) },Data(envelope.type.utf8),envelope.revision,Data(raw.utf8),Data(envelope.id.utf8)])
            }
        } else {
            try executeStoreStatement(db,sql:"INSERT INTO records(id,project_id,type,revision,data) VALUES (CAST(? AS TEXT),CAST(? AS TEXT),CAST(? AS TEXT),?,CAST(? AS TEXT)) ON CONFLICT(id) DO UPDATE SET project_id=excluded.project_id,type=excluded.type,revision=excluded.revision,data=excluded.data",arguments:[Data(envelope.id.utf8),envelope.projectID.map { Data($0.utf8) },Data(envelope.type.utf8),envelope.revision,Data(raw.utf8)])
        }
        if type == "attempt", previous == nil, !Self.hasRecordOverlay(db), fixtureStoreStatement == nil {
            includeInsertedAttemptInTaskRecordSelection(db,attempt:envelope.object,rowID:db.lastInsertedRowID)
        } else {
            invalidateTaskRecordSelection(db,type:type)
        }
        if let previousType = previous?["type"] as String?,previousType != type {invalidateTaskRecordSelection(db,type:previousType)}
        recordTaskReferenceWrite(referenceWrite)
        if type == "task",let pid = envelope.projectID,let statusID = value["status_id"] as? String,
           let prior = previous.map({ jsonObject($0["data"]) }),prior["status_id"] as? String != statusID,
           (try? record(db,statusID,type:"status"))?["category"] as? String == "done" {
            // Wake this exact ticket without resetting a sweep already underway.
            // A fresh token prevents a concurrent preparation from erasing it.
            let clock = Date()
            var retries = try ticketCleanupRetryEntries(db,project:pid)
            retries[id] = TicketCleanupRetry(at:clock)
            try saveTicketCleanupRetries(db,project:pid,entries:retries)
            let previous = Double(try String.fetchOne(db,sql:"SELECT value FROM metadata WHERE key=?",arguments:["ticket-cleanup-next:" + pid]) ?? "0") ?? 0
            try db.execute(sql:"INSERT OR REPLACE INTO metadata(key,value) VALUES (?,?)",arguments:["ticket-cleanup-next:" + pid,String(min(previous,clock.timeIntervalSince1970))])
        }
    }
    /// CL-363: SQL that runs in every command is prepared one time for each connection,
    /// not one time for each call. Preparation only changes: SQLite executes the exact
    /// statement and arguments, with its triggers, inside the caller's transaction.
    ///
    /// Use these two functions only for constant SQL text, or text with a small fixed set
    /// of forms. Text that contains a request value or a list of any length would grow the
    /// connection's statement cache without a limit.
    ///
    /// Thread safety: GRDB keeps the cache in the connection and uses a connection on one
    /// serial queue only. Each call ends with the statement reset (all rows are copied), so
    /// a later call with the same text, also from a nested read, finds it free. SQLite
    /// prepares a cached statement again by itself after a schema change.
    func fetchStoreRows(_ db: Database, sql: String, arguments: StatementArguments = StatementArguments()) throws -> [Row] {
        if let fixtureStoreRows { return try fixtureStoreRows(db, sql, arguments) }
        return try Row.fetchAll(db.cachedStatement(sql: sql), arguments: arguments)
    }
    func executeStoreStatement(_ db: Database, sql: String, arguments: StatementArguments) throws {
        if let fixtureStoreStatement { try fixtureStoreStatement(db, sql, arguments) }
        else { try db.cachedStatement(sql: sql).execute(arguments: arguments) }
    }
    /// The connection's kept statement for this exact text, for GRDB's typed fetches
    /// (`Int.fetchOne(statement)` decodes as `Int.fetchOne(db, sql:)` does). The rules above
    /// apply: constant text only, and each use ends (fetchOne, fetchAll, execute) before the
    /// next use starts. Never keep a cursor of this statement open across another call.
    func storeStatement(_ db: Database, _ sql: String) throws -> Statement { try db.cachedStatement(sql: sql) }
    // Each function below decodes as GRDB's `fetchOne(db, sql:)` / `fetchAll(db, sql:)` of the same type.
    func storeRow(_ db: Database, sql: String, arguments: StatementArguments = StatementArguments()) throws -> Row? {
        try Row.fetchOne(storeStatement(db, sql), arguments: arguments)
    }
    func storeInt(_ db: Database, sql: String, arguments: StatementArguments = StatementArguments()) throws -> Int? {
        try Int.fetchOne(storeStatement(db, sql), arguments: arguments)
    }
    func storeDouble(_ db: Database, sql: String, arguments: StatementArguments = StatementArguments()) throws -> Double? {
        try Double.fetchOne(storeStatement(db, sql), arguments: arguments)
    }
    func storeString(_ db: Database, sql: String, arguments: StatementArguments = StatementArguments()) throws -> String? {
        try String.fetchOne(storeStatement(db, sql), arguments: arguments)
    }
    func storeStrings(_ db: Database, sql: String, arguments: StatementArguments = StatementArguments()) throws -> [String] {
        try String.fetchAll(storeStatement(db, sql), arguments: arguments)
    }
    func event(_ db: Database, caller: Caller, project: String?, entity: String?, kind: String, data: JSON = [:]) throws {
        try requireWriter(db)
        var data = data
        if Self.ticketStatusEventKinds.contains(kind), let entity, let task = try? record(db,entity,type:"task") {
            data["to_status_id"] = task["status_id"]
            // CL-322: a system event (native closure release) keeps its supplied label.
            if data["actor_display"] as? String == nil { data["actor_display"] = author(db,caller) }
        }
        if let entity, let named = try? record(db,entity), named["title"] != nil || named["kind"] as? String == "triage" || named["kind"] as? String == "epic" {
            data["subject"] = ["id":entity,"key":named["key"] ?? NSNull(),"title":named["title"] ?? named["name"] ?? ""]
        }
        for field in ["triage_id","epic_id","from_epic_id","to_epic_id"] {
            if let id = data[field] as? String,let group = try? record(db,id,type:"group") { data[String(field.dropLast(3)) + "_key"] = group["key"] ?? "";data[String(field.dropLast(3)) + "_name"] = group["name"] ?? "" }
        }
        try appendEncodedEvent(db,caller:caller,project:project,entity:entity,kind:kind,data:Data((try jsonString(data)).utf8))
    }
    func appendEncodedEvent(_ db: Database,caller: Caller,project: String?,entity: String?,kind: String,data: Data) throws {
        try requireWriter(db)
        try executeStoreStatement(db,sql:"INSERT INTO events(id,project_id,entity_id,actor,kind,occurred_at,data) VALUES (CAST(? AS TEXT),CAST(? AS TEXT),CAST(? AS TEXT),CAST(? AS TEXT),?, ?,CAST(? AS TEXT))",arguments:[Data(uuid().utf8),project.map {Data($0.utf8)},entity.map {Data($0.utf8)},Data(caller.principal.utf8),kind,now(),data])
    }
    func revised(_ record: JSON) -> JSON { var r = record; r["revision"] = int(r,"revision") + 1; r["updated_at"] = now(); return r }
    func revision(_ p: JSON, _ r: JSON) throws {
        guard p["expected_revision"] != nil else { throw CoreError("REVISION_REQUIRED", "Read the current record before editing it.") }
        guard int(p,"expected_revision") == int(r,"revision") else { throw CoreError("REVISION_CONFLICT", "This record changed. Review the current version before saving.", details: ["current_revision": int(r,"revision")]) }
    }
    func owner(_ caller: Caller) throws { guard caller.isOwner else { throw CoreError("HUMAN_CHANNEL_REQUIRED", "This operation requires the authenticated app channel.") } }
    func worker(_ caller: Caller) throws { guard caller.role == "worker" || caller.isOwner else { throw CoreError("FORBIDDEN", "Assistant connections cannot handle work or change workflow rules.") } }
    func scope(_ db: Database, _ p: JSON, _ caller: Caller, write: Bool = false) throws -> String {
        let pid = try text(p,"project_id",max:100)
        let enrolled = caller.projectIDs.contains(where: { EnvelopeStorageIdentity.equal($0,pid) })
        let crossProject = !caller.isOwner && !enrolled
        if crossProject,try orchestratorGrant(db,caller) == nil {
            throw CoreError("FORBIDDEN", "This project is outside the connection grant.")
        }
        let project = try record(db,pid,type:"project")
        try assistantPermission(caller,pid,"read")
        if !caller.isOwner,let sid = caller.sessionID {
            // A named session must exist in this project. A missing record fails closed;
            // it never skips the execution-domain check.
            let session: JSON
            do { session = try scoped(db,sid,pid,type:"session",includeOrchestrator:crossProject) }
            catch let error as CoreError where error.code == "NOT_FOUND" { throw CoreError("FORBIDDEN","This connection has no registered session in this project.") }
            guard !bool(session,"restore_quarantined") else {throw CoreError("CONNECTION_REVOKED","Restored sessions require fresh native identity revalidation.")}
            if session["execution_domain"] != nil || caller.executionDomain != nil {
                guard let domain = caller.executionDomain,session["execution_domain"] as? String == domain else { throw CoreError("FORBIDDEN","This connection does not match its verified host execution domain.") }
            }
        }
        if caller.role == "worker" && !crossProject {
            guard let path = caller.workspace, let root = project["root_path"] as? String, !root.isEmpty, containsPath(root,canonical(path)) else { throw CoreError("ROOT_MISMATCH", "The worker's actual workspace is not bound to this project.") }
        }
        if write && bool(project,"archived"),!crossProject,try orchestratorGrant(db,caller) == nil {
            throw CoreError("PROJECT_ARCHIVED", "Restore the project before changing it.")
        }
        return pid
    }
    func scoped(_ db: Database, _ id: String, _ project: String, type: String, includeOrchestrator: Bool = true) throws -> JSON {
        var query = "SELECT " + Self.canonicalRecordColumns + " FROM records WHERE id = CAST(? AS TEXT) AND type = CAST(? AS TEXT) AND "
        var arguments: [DatabaseValueConvertible] = [Data(id.utf8),Data(type.utf8)]
        if type == "session" { query += Self.sessionProjectCandidate; arguments += [Data(project.utf8),Data(project.utf8)] }
        else { query += "project_id = CAST(? AS TEXT)"; arguments.append(Data(project.utf8)) }
        if MediaRoundDeletionGraph.mayOwn(type) {query += " AND " + MediaRoundDeletionGraph.visibleSQL()}
        let values = try readSnapshotCache.records(db,key:["scoped",id,project,type]) {try self.fetchStoreRows(db,sql:query,arguments:StatementArguments(arguments))}
        if let value = values.first {return value}
        if type == "session",includeOrchestrator,let session = try orchestratorSession(db,project,id:id) {return session}
        throw CoreError("NOT_FOUND", "This record is not available in this project.")
    }
    func task(_ db: Database, _ p: JSON, _ pid: String) throws -> JSON {
        if let id = p["task_id"] as? String ?? p["id"] as? String { return try scoped(db,id,pid,type:"task") }
        if let key = p["key"] as? String {
            let matches = try readSnapshotCache.records(db,key:["task-key",pid,key]) {
                try self.fetchStoreRows(db,sql:"SELECT "+Self.canonicalRecordColumns+" FROM records WHERE type='task' AND project_id=CAST(? AS TEXT) AND json_extract(data,'$.key')=CAST(? AS TEXT) COLLATE BINARY ORDER BY rowid LIMIT 2",arguments:[Data(pid.utf8),Data(key.utf8)])
            }
            guard matches.count <= 1 else {throw CoreError("AMBIGUOUS_TASK","More than one ticket uses this display key. Select its stable internal ID.")}
            if let match = matches.first {return match}
        }
        throw CoreError("NOT_FOUND", "Select a task in this project.")
    }
    func author(_ db: Database, _ c: Caller) -> String {
        if c.isOwner { return "You" }
        if let sid = c.sessionID, let s = try? record(db,sid,type:"session") { return s["label"] as? String ?? c.role.capitalized }
        return c.role.capitalized
    }
    /// CL-72: a sealed cursor needs no stored row, so no method grows the cursors table.
    func cursor(_ db: Database, caller: Caller, scope: String, sequence specifiedSequence: Int? = nil) throws -> String {
        let sequence = try specifiedSequence ?? Int.fetchOne(storeStatement(db,"SELECT COALESCE(MAX(seq),0) FROM events")) ?? 0
        return try SealedCursor.seal(sequence:sequence,created:Date().timeIntervalSince1970,binding:SealedCursor.binding(principal:caller.principal,scope:scope,incarnation:incarnation),key:cursorKey)
    }
    func cursorSequence(_ db: Database, _ p: JSON, caller: Caller, scope: String) throws -> Int {
        guard let token = p["cursor"] as? String else { return 0 }
        if token.hasPrefix(SealedCursor.prefix) {
            guard let sequence = SealedCursor.open(token,binding:SealedCursor.binding(principal:caller.principal,scope:scope,incarnation:incarnation),key:cursorKey) else { throw CoreError("CURSOR_RESET","Refresh this authorized view before continuing.") }
            return sequence
        }
        // A row issued before sealed cursors stays valid until it expires and is pruned.
        guard let row = try Row.fetchOne(db,sql:"SELECT sequence,created_at,typeof(principal) AS ptype,typeof(scope) AS stype,typeof(incarnation) AS itype,CAST(principal AS BLOB) AS pbytes,CAST(scope AS BLOB) AS sbytes,CAST(incarnation AS BLOB) AS ibytes FROM cursors WHERE token=CAST(? AS TEXT) COLLATE BINARY",arguments:[Data(token.utf8)]),
              row["ptype"] as String == "text",row["stype"] as String == "text",row["itype"] as String == "text",
              row["pbytes"] as Data == Data(caller.principal.utf8),row["sbytes"] as Data == Data(scope.utf8),row["ibytes"] as Data == Data(incarnation.utf8),
              case .int64(let sequence) = (row["sequence"] as DatabaseValue).storage,sequence >= 0,
              let created = Double.fromDatabaseValue(row["created_at"]),created.isFinite,
              Date().timeIntervalSince1970 >= created,Date().timeIntervalSince1970 - created < 86400 else {throw CoreError("CURSOR_RESET","Refresh this authorized view before continuing.")}
        return Int(sequence)
    }
    public func handle(method: String, params: [String: Any], caller: Caller) throws -> [String: Any] {
        try handle(method:method,params:params,caller:caller,observeOperationWriterWait:nil)
    }
    public func handle(method: String, params: [String: Any], caller: Caller,observeOperationWriterWait: ((TimeInterval) -> Void)?,
                       observeStoragePhase: ((String,TimeInterval) -> Void)? = nil,expectedAuthorizationGeneration: String? = nil) throws -> [String: Any] {
        // CL-362: a transient descriptor shortage must not fail an ordinary attachment.
        func attempt() throws -> JSON {
            try ServiceHoldWatchdog.withWorkLabel(method) {
                try handleAttempt(method:method,params:params,caller:caller,observeOperationWriterWait:observeOperationWriterWait,
                                  observeStoragePhase:observeStoragePhase,expectedAuthorizationGeneration:expectedAuthorizationGeneration)
            }
        }
        guard method == "attachment_add" else {return try attempt()}
        return try StorageFailureReport.retryingTransient {try attempt()}
    }
    /// The service supplies authenticated reads from its independent lane.
    /// Existing authority-changing continuations keep their ordinary admission.
    public func handleIndependentRead(method: String,params: [String: Any],caller: Caller,expectedAuthorizationGeneration: String? = nil,
                                      observeOperationWriterWait: ((TimeInterval) -> Void)? = nil) throws -> [String: Any] {
        guard Self.readMethods.contains(method) else {throw CoreError("UNSUPPORTED_METHOD","This command needs write admission.")}
        if readers == nil {
            let unavailable = readerUnavailable()
            guard method == "service_info", !caller.isOwner, caller.sessionID == nil, params.isEmpty else {throw unavailable}
            let lease = try storageAdmission.acquire();defer {lease.finish()}
            return addingWriteAdmission(["data":unboundServiceInfo(caller)])
        }
        return try handleAttempt(method:method,params:params,caller:caller,observeOperationWriterWait:observeOperationWriterWait,
            observeStoragePhase:nil,expectedAuthorizationGeneration:expectedAuthorizationGeneration,independentRead:true)
    }
    private func handleAttempt(method: String, params: [String: Any], caller: Caller,observeOperationWriterWait: ((TimeInterval) -> Void)?,
                               observeStoragePhase: ((String,TimeInterval) -> Void)?,expectedAuthorizationGeneration: String?,
                               independentRead: Bool = false) throws -> [String: Any] {
        // Validation, preparation and owner projection also bridge Foundation
        // objects outside the SQL callbacks. Bound their lifetime on this thread.
        try autoreleasepool {
            guard ["owner","worker","assistant"].contains(caller.role),!caller.installation.isEmpty else {throw CoreError("FORBIDDEN","An authenticated connection is required.")}
            guard let encoded = try? JSONSerialization.data(withJSONObject:params),encoded.count <= 2_000_000 else {throw CoreError("INVALID_INPUT","Command input is too large or invalid.")}
            try validateInput(method,params,caller)
            if method == "operation_get" {return addingWriteAdmission(try commandOperationRead(params:params,caller:caller,
                observeWriterWait:observeOperationWriterWait,independentRead:independentRead)!)}
            if method == "command_status" {
                return addingWriteAdmission(try commandOperationRead(params:params,caller:caller,byCommand:true,
                    observeWriterWait:observeOperationWriterWait,independentRead:independentRead) ?? backupCommandStatus(params:params,caller:caller))
            }
            var admittedWrite = false
            let admittedReply: JSON? = try commandOperations.withAdmission(principal:caller.principal,command:params["command_id"] as? String) {
                let legacyReserved = backupWrites.hasReservedCommand(params:params,caller:caller)
                let scheduled = Thread.current.threadDictionary[commandOperations.contextKey] != nil
                if commandOperations.enabled,!scheduled,
                   try hasCommandOperation(params:params,caller:caller) || (!legacyReserved && needsCommandOperation(method:method,params:params,caller:caller)) {
                    return try acceptCommandOperation(method:method,params:params,caller:caller,observeWriterWait:observeOperationWriterWait,
                        expectedGeneration:expectedAuthorizationGeneration,preferImmediateWriter:independentRead)
                }
                // The scheduled deletion admits its own bounded writer steps.
                if scheduled, ["media_round_delete", BatchReviewOverlay.method].contains(method), !legacyReserved {return nil}
                // CL-410: a hook confirmation is refused during a capture and never queued. The note repeats at a later tool call.
                if method == "codex_hook_confirm",!legacyReserved {
                    switch backupWrites.admitWriterDependentRead() {
                    case .reply(var result):result["command_id"] = params["command_id"];return result
                    case .run:admittedWrite = true
                    }
                } else if (!Self.readMethods.contains(method) && method != "backup_create") || legacyReserved {
                    switch try backupWrites.admit(method:method,params:params,caller:caller,admission:storageAdmission,authorization:{
                        try backupWriteAuthorization(params:params,caller:caller,expectedGeneration:expectedAuthorizationGeneration)
                    }) {
                    case .reply(let result):return result
                    case .run:admittedWrite = true
                    }
                }
                return nil
            }
            if let admittedReply {return addingWriteAdmission(admittedReply)}
            // Admission locks never span file work or domain execution.
            defer {if admittedWrite {backupWrites.finishWrite()}}
            return addingWriteAdmission(try handleCommand(method:method,params:params,caller:caller,
                observeStoragePhase:observeStoragePhase,expectedAuthorizationGeneration:expectedAuthorizationGeneration,independentRead:independentRead))
        }
    }
    func executeBackupQueuedWrite(method: String,params: JSON,caller: Caller, authorizationGeneration: String? = nil) throws -> JSON {
        try ServiceHoldWatchdog.withWorkLabel(method) {
            try autoreleasepool {
                if method == BatchReviewOverlay.method {
                    return try handleCommand(method:method,params:params,caller:caller,
                                             expectedAuthorizationGeneration:authorizationGeneration,batchReviewAdmission:.backupQueueHead)
                }
                return try handleCommand(method:method,params:params,caller:caller)
            }
        }
    }
    /// Internal native-send fences require a committed receipt before external
    /// I/O. Nil defers the entire send without creating an uncertainty record.
    public func handleIfWriteAvailable(method: String,params: [String:Any],caller: Caller) throws -> [String:Any]? {
        // Native send fences need a committed result, never an operation's
        // acceptance receipt or a second execution of an accepted intent.
        if try hasCommandOperation(params:params,caller:caller) {return nil}
        guard backupWrites.admitWithoutQueue() else {return nil}
        defer {backupWrites.finishWrite()}
        return try ServiceHoldWatchdog.withWorkLabel(method) {
            addingWriteAdmission(try handleCommand(method:method,params:params,caller:caller))
        }
    }
    public func withImmediateWriteAccess<T>(_ body: () throws -> T) rethrows -> T? {
        try backupWrites.withImmediateAccess(body)
    }
    private func handleCommand(method: String, params: [String: Any], caller: Caller,
                               observeStoragePhase: ((String,TimeInterval) -> Void)? = nil,expectedAuthorizationGeneration: String? = nil,
                               independentRead: Bool = false, batchReviewAdmission: BatchReviewAdmission = .ordinary) throws -> [String: Any] {
        func storagePhaseStart() -> TimeInterval? { observeStoragePhase.map { _ in ProcessInfo.processInfo.systemUptime } }
        func finishStoragePhase(_ phase: String, since start: TimeInterval?) {
            if let start { observeStoragePhase?(phase,ProcessInfo.processInfo.systemUptime-start) }
        }
        guard ["owner","worker","assistant"].contains(caller.role), !caller.installation.isEmpty else { throw CoreError("FORBIDDEN", "An authenticated connection is required.") }
        guard let encoded = try? JSONSerialization.data(withJSONObject:params), encoded.count <= 2_000_000 else { throw CoreError("INVALID_INPUT", "Command input is too large or invalid.") }
        try validateInput(method,params,caller)
        // Worker media uses the same prepared capture boundary, with a separate
        // allowlist and projections. An overlapping name never grants owner authority.
        if caller.role == "worker", Self.mediaWorkerMethods.contains(method) {
            // CL-517: the round list is a reader-only query. Without the pool it refuses at once;
            // it never waits for, or runs behind, writer admission.
            if method == "media_round_list", readers == nil {
                throw CoreError("MEDIA_READ_LANE_UNAVAILABLE","The round list needs a separate read lane. Retry the list.")
            }
            // Other worker reads use the pool; without it, admit the writer atomically with capture.
            let writerRead = Self.mediaWorkerReads.contains(method) && readers == nil
            if writerRead {
                switch backupWrites.admitWriterDependentRead() {
                case .reply(let result):return result
                case .run:break
                }
            }
            defer {if writerRead {backupWrites.finishWrite()}}
            do {
                let value = try executeMediaWorkerChannel(method:method,params:params,caller:caller,
                    expectedAuthorizationGeneration:expectedAuthorizationGeneration,observeStoragePhase:observeStoragePhase)
                var reply: JSON = ["data":value]
                if !Self.mediaWorkerReads.contains(method) { reply["command_id"] = params["command_id"] }
                return reply
            } catch let error as DatabaseError {
                if let command = params["command_id"] as? String { throw storageOutcomeFailure(error,command:command) }
                throw error
            }
        }
        // CL-116 native owner media boundary prepares outside the ordinary writer.
        if Self.mediaOwnerMethods.contains(method) {
            // Original/lease reads change reader holds. Safe projections use
            // the pool, retaining admission if only the writer is available.
            let writerRead = Self.mediaOwnerReads.contains(method) && (!Self.mediaOwnerPoolReads.contains(method) || readers == nil)
            if writerRead {
                try owner(caller)
                _ = try backupWriteAuthorization(params:params,caller:caller)
                switch backupWrites.admitWriterDependentRead() {
                case .reply(let result):return result
                case .run:break
                }
            }
            defer {if writerRead {backupWrites.finishWrite()}}
            do {
                let value = try executeMediaOwnerChannel(method:method,params:params,caller:caller,observeStoragePhase:observeStoragePhase)
                var reply: JSON = ["data":value]
                if !Self.mediaOwnerReads.contains(method) {reply["command_id"] = params["command_id"]}
                return reply
            } catch let error as DatabaseError {
                if let command = params["command_id"] as? String {throw storageOutcomeFailure(error,command:command)}
                throw error
            }
        }
        let operationLease = try storageAdmission.acquire()
        defer { operationLease.finish() }
        if method == BatchReviewOverlay.method {
            do {
                let output = try executeBatchReview(params: params, caller: caller, expectedGeneration: expectedAuthorizationGeneration,
                                                    admission: batchReviewAdmission)
                let decorated = readers.map { addingRecipientNotices($0, output: output, params: params, caller: caller) } ?? output
                return commandManagedPathProjection(decorated, caller: caller, command: params["command_id"] as? String)
            } catch let error as DatabaseError {
                guard let command = params["command_id"] as? String else { throw error }
                throw storageOutcomeFailure(error, command: command)
            }
        }
        if Self.storageRestoreMethods.contains(method) {return try executeStorageRestore(method:method,params:params,caller:caller)}
        if Self.storageBackupPruningMethods.contains(method) {
            return try executeStorageBackupPruning(method:method,params:params,caller:caller,
                expectedAuthorizationGeneration:expectedAuthorizationGeneration)
        }
        if Self.projectImportMethods.contains(method) {
            let writerRead = Self.readMethods.contains(method) && readers == nil
            if writerRead {
                switch backupWrites.admitWriterDependentRead() {
                case .reply(let result):return result
                case .run:break
                }
            }
            defer {if writerRead {backupWrites.finishWrite()}}
            return try executeProjectImport(method:method,params:params,caller:caller,
                expectedAuthorizationGeneration:expectedAuthorizationGeneration)
        }
        if method == "task_purge_preview" {
            guard let readers else {throw CoreError("CLEANUP_READ_LANE_UNAVAILABLE","A purge preview needs a separate read lane. Retry the preview.")}
            return commandManagedPathProjection(try executePureRead(readers,method:method,params:params,caller:caller),caller:caller,command:params["command_id"] as? String)
        }
        if method == "storage_missing_list" {
            guard let readers else {
                throw CoreError("STORAGE_CENSUS_READ_LANE_UNAVAILABLE","The managed-file census needs a separate read lane. Retry the census.")
            }
            return try executePureRead(readers,method:method,params:params,caller:caller,
                expectedAuthorizationGeneration:independentRead ? expectedAuthorizationGeneration : nil)
        }
        let workerOriginalRange = caller.role == "worker" && method == "attachment_read"
            && params["representation"] as? String == "original"
            && (params["offset"] != nil || params["length"] != nil)
        if workerOriginalRange, readers == nil { throw readerUnavailable() }
        // CL-72: a pure read runs on a read-only connection, without the object gate or the
        // writer. A read that turns out to write (for example a first cleanup preview) runs
        // again on the writer path below.
        if Self.pureReadMethods.contains(method),let readers {
            do {
                let generation = independentRead ? expectedAuthorizationGeneration : nil
                return commandManagedPathProjection(try executePureRead(readers,method:method,params:params,caller:caller,
                    expectedAuthorizationGeneration:generation),caller:caller,command:params["command_id"] as? String)
            }
            catch let failure as ManagedOriginalReadFailure where workerOriginalRange {
                managedOriginalAvailability.submit(failure, caller:caller,
                    authorizationGeneration:expectedAuthorizationGeneration, router:self)
                throw failure.failure
            }
            catch let error where Self.needsWriter(error) {}
        }
        // A read-only attempt may discover a required hold, availability
        // observation or first cleanup preview. Admit its writer continuation
        // atomically with capture; a locked read is retryable, never a queued write.
        let writerRead = Self.readMethods.contains(method)
        if writerRead {
            switch backupWrites.admitWriterDependentRead() {
            case .reply(let result):return result
            case .run:break
            }
        }
        defer {if writerRead {backupWrites.finishWrite()}}
        // A crash-left export reserves its intent before other commands can
        // prepare files. Ticket capture has no file preparation: its writer
        // checks the same reservation before creating or replaying a ticket.
        var firstDigest: String?
        if method != "task_create",!Self.readMethods.contains(method),let command = params["command_id"] as? String {
            let digest = hash(Data((method + (try jsonString(params))).utf8))
            let waiting = storagePhaseStart()
            try ArchiveStorageGate.withExclusive(root:root,files:gateFiles) { _ in
                finishStoragePhase("object_gate_wait_ms",since:waiting)
                firstDigest = digest
                try requirePendingExportIntent(command:command,digest:digest,caller:caller)
            }
        }
        let commandDigest = firstDigest
        if method == "backup_create" {
            do { return try executeStorageBackup(params:params,caller:caller) }
            catch let error as DatabaseError {
                guard let command = params["command_id"] as? String else {throw error}
                throw storageOutcomeFailure(error,command:command)
            }
        }
        // CL-71: large file and git work runs before the object gate and the SQL writer.
        var preparation = try prepareCommandFiles(method:method,params:params,caller:caller)
        // CL-344: archive cleanup's reference scan reads a snapshot before the writer.
        preparation.archiveCleanupScan = prepareArchiveCleanupScan(method:method,params:params)
        defer { finishArchiveCleanupScan(preparation.archiveCleanupScan) }
        if method == "human_request_answer" { preparation.humanRequestFiles = try prepareHumanRequestAnswerFiles(params:params,caller:caller) }
        defer { finishHumanAnswerImportStages(preparation.humanRequestFiles?.imports.values.map(\.params) ?? [],caller:caller) }
        var createdCaptures = preparation.pending, publishedExports: [ExportPublication] = []
        defer { finishSourceCaptures(createdCaptures); finishExportPublications(publishedExports) }
        let managedImport: ManagedAttachmentPreparation?
        do { managedImport = try prepareManagedAttachmentImport(method:method,params:params,caller:caller,access:managedImportAccessOutsideWriter()) }
        catch {
            try? ArchiveStorageGate.withExclusive(root: root,files:gateFiles) { _ in try dbQueue.writeWithoutTransaction { db in try self.recordManagedImportPreparationFailure(db,method:method,params:params,caller:caller,error:error) } }
            throw error
        }
        // CL-410 F6: with a reader pool, the recipient scans run after the writer and the object gate are free.
        var noticesAfterWriter = false
        let write: (Database,ArchiveStoragePermit,PreparedManualTicketPurge?,PreparedWorkClaimRecordSelection?) throws -> JSON = {db,permit,preparedPurge,preparedClaim in
            // Decode/encode temporaries belong to this command. Drain on the writer's thread;
            // a pool on the calling service queue cannot guarantee that lifetime.
            self.commandPreparation = preparation; self.inlineSourceCaptures = []; self.consumedSourceCaptures = []; self.exportPublications = []
            defer { createdCaptures += self.inlineSourceCaptures; publishedExports += self.exportPublications; self.commandPreparation = CommandPreparation(); self.inlineSourceCaptures = []; self.consumedSourceCaptures = []; self.exportPublications = [] }
            if method == "export_project" {
                do { return try self.executeProjectExport(db,params,caller,permit:permit) }
                catch let error as DatabaseError {
                    guard let command = params["command_id"] as? String else { throw error }
                    throw self.storageOutcomeFailure(error,command:command)
                }
            }
            self.managedAttachmentPreparation = managedImport
            defer { self.managedAttachmentPreparation = nil }
            var output: JSON = [:]
            let transactionStarted = storagePhaseStart()
            let purgeDeadline = preparedPurge.map { _ in MaintenanceDeadline(seconds:ManualTicketPurgeBudget.writerSeconds) }
            var beganPurgeTransaction = false
            func transact() throws { try self.withValidatedDomainTransaction(db,deadline:purgeDeadline) {
                beganPurgeTransaction = purgeDeadline != nil
                let bodyStarted = storagePhaseStart()
                defer {finishStoragePhase("domain_transaction_body_ms",since:bodyStarted)}
                if !caller.isOwner,let pid = params["project_id"] as? String {
                    if let expectedAuthorizationGeneration {
                        // A transport that queued after authentication checks
                        // its current registration in this writer snapshot.
                        _ = try self.backupWriteAuthorization(db,params:params,caller:caller,expectedGeneration:expectedAuthorizationGeneration)
                    } else { _ = try self.scope(db,["project_id":pid],caller) }
                    if caller.role == "assistant" {
                        let permission = method == "task_create" ? "create_drafts_on_request" : (["message_send","agent_message_send","attachment_add","attachment_update","agent_resolve"].contains(method) ? "post_notes_on_request" : (["message_ack","assistant_inbox"].contains(method) ? "receive_messages" : "read"))
                        try self.assistantPermission(caller,pid,permission)
                    }
                }
                let writes = !Self.readMethods.contains(method)
                var command = ""
                var digest = ""
                if writes {
                    command = try text(params,"command_id",max:100)
                    guard UUID(uuidString:command) != nil else { throw CoreError("INVALID_INPUT", "command_id must be a UUID.") }
                    digest = try commandDigest ?? hash(Data((method + (try jsonString(params))).utf8))
                    try self.requirePendingCommandIntent(db,command:command,digest:digest,caller:caller)
                    // (principal, command_id) is the primary key, so the first row is the only row.
                    if let row = try self.fetchStoreRows(db,sql:"SELECT digest,result FROM commands WHERE principal=? AND command_id=?",arguments:[caller.principal,command]).first {
                        guard (row["digest"] as String) == digest else { throw CoreError("IDEMPOTENCY_CONFLICT", "This command ID was already used with different input.") }
                        output = jsonObject(row["result"])
                        if Self.isPrunedResult(output) { throw Self.expiredCommandError(command) }
                        output["replayed"] = true
                        try self.refreshReplayedClaim(db,method:method,output:&output,caller:caller)
                        if method == "batch_claim",let data = output["data"] as? JSON { output["data"] = try self.replayBatchClaims(db,data,caller) }
                        return .commit
                    }
                }
                var membershipBefore: [JSON] = []
                if Self.triageStatusMethods.contains(method),let pid = params["project_id"] as? String {
                    membershipBefore = try self.currentTriageMemberships(db,project:pid)
                }
                var data: JSON
                if method == "task_purge" {
                    // Same connection for both version reads. Check after the
                    // writer transaction has obtained its lock, before writing
                    // anything. The snapshot and transaction exclude WAL races.
                    guard let preparedPurge else {throw TicketPurgeSnapshotChanged()}
                    try preparedPurge.validate()
                    data = try self.taskPurge(db,params,caller,prepared:preparedPurge.plan,preparedWrites:preparedPurge.writes,writerDeadline:purgeDeadline)
                } else if let preparedClaim {
                    // Authorization and the original command receipt have
                    // already established the writer's SQLite snapshot.
                    data = try self.withPreparedWorkClaimRecordSelection(db,prepared:preparedClaim) {
                        try self.dispatch(db,method:method,p:params,c:caller)
                    }
                } else {data = try self.dispatch(db,method:method,p:params,c:caller)}
                if Self.triageStatusMethods.contains(method),let pid = params["project_id"] as? String { data["triage_effect"] = try self.triageCommandEffect(db,before:membershipBefore,project:pid,method:method) }
                output = ["data":data,"event_cursor":try self.cursor(db,caller:caller,scope:try self.authorizationScope(db,caller))]
                if writes {
                    output["command_id"] = command
                    var durable = output
                    if var d = durable["data"] as? JSON { d.removeValue(forKey:"claim_token"); durable["data"] = self.redactBatchClaims(d) }
                    try self.executeStoreStatement(db,sql:"INSERT INTO commands(principal,command_id,digest,result) VALUES (?,?,?,?)",arguments:[caller.principal,command,digest,try jsonString(durable)])
                }
                return .commit
            } }
            do {
                if let purgeDeadline {try purgeDeadline.withSQLite(db,transact)}
                else {try transact()}
                finishStoragePhase("domain_transaction_ms",since:transactionStarted)
            } catch {
                finishStoragePhase("domain_transaction_ms",since:transactionStarted)
                if purgeDeadline != nil,
                   error is MaintenanceStepDeferred || (error as? DatabaseError)?.resultCode == .SQLITE_INTERRUPT {
                    throw ManualTicketPurgeBudget.writerLimit
                }
                if purgeDeadline != nil,!beganPurgeTransaction,let databaseError = error as? DatabaseError,
                   [.SQLITE_BUSY,.SQLITE_LOCKED].contains(databaseError.resultCode) {
                    throw CoreError("STORE_BUSY","Permanent ticket removal could not take the database writer. Retry the same command after the writer is free.")
                }
                // The failed read transaction has rolled back. Persist only its
                // bounded availability observation in a separate transaction.
                if let observation = error as? ManagedOriginalReadFailure {
                    try? self.persistManagedAttachmentReadFailure(db,observation:observation,caller:caller)
                    throw observation.failure
                }
                if let databaseError = error as? DatabaseError, let command = params["command_id"] as? String {
                    throw self.storageOutcomeFailure(databaseError,command:command)
                }
                throw error
            }
            var maintenanceWarning = method == "epic_delete" ? nil : self.currentStorageMaintenanceWarning()
            do {output = try self.addingTicketObjectDeletionReceipt(db,output:output)}
            catch {maintenanceWarning = maintenanceWarning ?? .retryPending}
            // Dynamic recipient notices are not part of the durable command outcome.
            // Replayed commands observe current pending deliveries without replaying an answer.
            if !CommandMethods.codexHookOnly.contains(method) {
                if self.readers == nil {
                    do { output = try self.addingHumanAnswerNotices(db,output:output,params:params,caller:caller) }
                    catch { output = self.addingHumanAnswerNoticeFailure(db,output,caller:caller) }
                } else { noticesAfterWriter = true }
            }
            return self.commandManagedPathProjection(self.addingStorageMaintenanceNotice(output, warning: maintenanceWarning),caller:caller,command:params["command_id"] as? String)
        }
        func commit(_ preparedPurge: PreparedManualTicketPurge? = nil,claim: PreparedWorkClaimRecordSelection? = nil) throws -> JSON {
            let waiting = storagePhaseStart()
            return try ArchiveStorageGate.withExclusive(root:root,files:gateFiles) {permit in
                finishStoragePhase("object_gate_wait_ms",since:waiting)
                let acquired = method == "task_purge" ? storagePhaseStart() : nil
                defer {finishStoragePhase("object_gate_hold_ms",since:acquired)}
                let writerQueued = storagePhaseStart()
                return try dbQueue.writeWithoutTransaction {db in
                    finishStoragePhase("storage_writer_queue_ms",since:writerQueued)
                    let writerAcquired = method == "task_purge" ? storagePhaseStart() : nil
                    defer {finishStoragePhase("storage_writer_hold_ms",since:writerAcquired)}
                    return try autoreleasepool {try write(db,permit,preparedPurge,claim)}
                }
            }
        }
        let writerOutput: JSON
        switch method {
        case "task_purge":
            writerOutput = try withManualTicketPurgePreparation(params,caller,observeStoragePhase:observeStoragePhase) {try commit($0)}
        case "work_claim":
            let preparedAt = storagePhaseStart()
            writerOutput = try withWorkClaimRecordPreparation(params:params,caller:caller) {selection in
                finishStoragePhase(selection == nil ? "claim_record_selection_fallback_ms" : "claim_record_selection_ms",since:preparedAt)
                return try commit(claim:selection)
            }
        default:
            writerOutput = try commit()
        }
        guard noticesAfterWriter,let readers else { return writerOutput }
        return autoreleasepool { addingRecipientNotices(readers,output:writerOutput,params:params,caller:caller) }
    }
    private func addingRecipientNotices(_ readers: DatabasePool,output: JSON,params: JSON,caller: Caller) -> JSON {
        do {
            return try readers.read { db in
                do { return try self.addingHumanAnswerNotices(db,output:output,params:params,caller:caller) }
                catch { return self.addingHumanAnswerNoticeFailure(db,output,caller:caller) }
            }
        } catch { return addingRecipientNoticesUnavailable(output,caller:caller) }
    }
    func refreshReplayedClaim(_ db: Database,method: String,output: inout JSON,caller: Caller) throws {
        guard ["work_claim","work_child_accept","work_handoff_accept","work_takeover"].contains(method),
              var data = output["data"] as? JSON,let id = data["id"] as? String,
              var attempt = try? record(db,id,type:"attempt"),attempt["state"] as? String == "active",
              attempt["principal"] as? String == caller.principal,
              attempt["incarnation"] as? String == incarnation else { return }
        let projectID = try StoredRecord(attempt,family:"attempt").string("project_id")
        guard attempt["session_authorization_generation"] as? String == (try callerSessionGeneration(db,caller,project:projectID)) else { return }
        let token = uuid()+uuid()
        attempt["token_hash"] = hash(Data(token.utf8))
        try save(db,attempt,type:"attempt")
        data["claim_token"] = token
        output["data"] = data
    }
    func requireNamedStoreRoot() throws {
        try gateFiles.requireNamedRoot(root)
    }
    /// Closes the read-only connections before the writer, so the writer's close can
    /// checkpoint the WAL as the store's last connection. The lifecycle owner must
    /// first stop new work and finish all active commands/maintenance; this method
    /// does not establish that drain itself.
    public func closeStore() throws {
        epicReferenceIndex.stop()
        managedOriginalAvailability.close()
        if let walCheckpoint {
            dbQueue.writeWithoutTransaction(work:"sqlite_checkpoint_lane_close") { walCheckpoint.remove(from:$0) }
            try walCheckpoint.close()
            self.walCheckpoint = nil
        }
        try ticketCleanupReaders?.close()
        try readerPool.close()
        try dbQueue.close()
    }
    /// Every read method starts on the read-only connections (finding 2a41447f). A read that
    /// writes (an owner's original read issues a reader hold; an availability repair or a
    /// cleanup preview saves a record) or a failed whole-file read can run again on the
    /// writer path. A worker's failed range read defers its availability observation.
    static let pureReadMethods: Set<String> = readMethods
    static func needsWriter(_ error: Error) -> Bool {
        if error is ManagedOriginalReadFailure { return true }
        if let error = error as? CoreError { return ["WRITER_REQUIRED","DOMAIN_TRANSACTION_REQUIRED"].contains(error.code) }
        if let error = error as? DatabaseError { return error.resultCode == .SQLITE_READONLY }
        return false
    }
    func executePureRead(_ readers: DatabasePool,method: String,params: [String: Any],caller: Caller,
                         expectedAuthorizationGeneration: String? = nil) throws -> [String: Any] {
        try readers.read { db in try readSnapshotCache.withSnapshot(db,caller:caller) {
            if let expectedAuthorizationGeneration, let project = caller.projectIDs.first {
                let generation = try self.backupWriteAuthorization(db,params:["project_id":project],caller:caller)
                guard generation == expectedAuthorizationGeneration else {
                    throw CoreError("CONNECTION_REVOKED","The session registration changed before the read could start.")
                }
            }
            if !caller.isOwner,let pid = params["project_id"] as? String {
                _ = try self.scope(db,["project_id":pid],caller)
                if caller.role == "assistant" { try self.assistantPermission(caller,pid,["message_ack","assistant_inbox"].contains(method) ? "receive_messages" : "read") }
            }
            let data = try self.dispatch(db,method:method,p:params,c:caller)
            var output: JSON = ["data":data,"event_cursor":try self.cursor(db,caller:caller,scope:try self.authorizationScope(db,caller))]
            if CommandMethods.codexHookOnly.contains(method) { return output }
            do { output = try self.addingHumanAnswerNotices(db,output:output,params:params,caller:caller) }
            catch { output = self.addingHumanAnswerNoticeFailure(db,output,caller:caller) }
            return output
        }}
    }
    /// CL-70: after the command, a capture that a committed record names loses only its
    /// marker; any other capture this command wrote is removed.
    func finishSourceCaptures(_ captures: [PendingSourceCapture]) {
        guard !captures.isEmpty else { return }
        try? dbQueue.read { db in _ = self.discardUncommittedSourceCaptures(db, captures) }
    }
    static let readMethods = CommandMethods.coreReads
}
