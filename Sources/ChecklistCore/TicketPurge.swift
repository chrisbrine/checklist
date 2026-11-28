import Foundation
import GRDB

struct PurgeRow {
    let id: String
    let type: String
    let project: String?
    let value: JSON
    var key: Data {Data(id.utf8)}
}
/// Exact, pass-local reference closure. A shared history observation and every
/// ticket plan reuse this graph so container rewrites are tokenized only once.
struct TicketPurgeReferenceGraph {
    let taskID: Data
    let projectID: Data
    let owned: Set<Data>
    let groups: [PurgeRow]
    let groupValues: [Data:JSON]
    let references: [Data:Set<Data>]
    let relevant: Set<Data>
    let removed: [PurgeRow]
    let shared: [PurgeRow]
}

struct TicketPurgePlan {
    let owned: [PurgeRow]
    let byteCleanupOwners: [PurgeRow]
    let removed: [PurgeRow]
    let shared: [PurgeRow]
    let groups: [PurgeRow]
    let events: [Row]
    let byteDeletion: TicketObjectDeletionPlan
    let impact: JSON
    let digest: String
}

struct PreparedManualTicketPurge {
    struct Writes {
        let commandRows: String
        let commandCount: Int
        let recordIDsByType: [(type: String, ids: String, count: Int)]
        let eventSequences: String

        init(plan: TicketPurgePlan, commands: [Row], budget: ManualTicketPurgeBudget) throws {
            commandRows = try jsonString(commands.map { $0["cleanup_row"] as Int64 })
            commandCount = commands.count
            recordIDsByType = try Dictionary(grouping:plan.removed,by:\.type).map { type, rows in
                (type,try jsonString(rows.map(\.id)),rows.count)
            }
            eventSequences = try jsonString(plan.events.map { $0["seq"] as Int64 })
            try budget.retain(commandRows.utf8.count + eventSequences.utf8.count)
            for entry in recordIDsByType {try budget.retain(entry.type.utf8.count + entry.ids.utf8.count)}
        }
    }

    let plan: TicketPurgePlan
    let writes: Writes
    let reader: DatabaseQueue
    let version: Int64

    func validate() throws {
        guard try CommandRouter.ticketPurgeReadVersion(reader) == version else {throw TicketPurgeSnapshotChanged()}
    }
}

struct TicketPurgeSnapshotChanged: Error {}

extension CommandRouter {
    func requirePurgeSafe(_ db: Database, task: JSON, automatic: Bool = false) throws {
        guard !bool(task,"purged") else {throw CoreError("TICKET_PURGED","This ticket was already permanently removed.")}
        guard let key = task["key"] as? String,!key.isEmpty else {throw CoreError("PURGE_REFERENCE_REQUIRED","A stable ticket key is required before permanent removal.")}
        try requireRetirementSafe(db,task:task)
        guard automatic || bool(task,"trashed") else {throw CoreError("TRASH_REQUIRED","Move this ticket to Trash before permanently removing it.")}
        let pending =
            try Bool.fetchOne(
                db,
                sql: "SELECT EXISTS(SELECT 1 FROM records WHERE type='request' AND project_id=? AND json_extract(data,'$.task_id')=? AND json_extract(data,'$.state')='pending')",
                arguments: [(try StoredRecord(task, family: "task").string("project_id")), (try StoredRecord(task, family: "task").string("id"))]) ?? false
        guard !pending else {throw CoreError("OWNER_REQUEST_PENDING","Answer or cancel this ticket's pending owner request before permanently removing it.")}
    }

    /// Exact ownership closure reused before shared backup/history observation.
    /// References from another ticket never become ownership through a parent.
    func ticketPurgeOwnedKeys(all: [PurgeRow],pid: String,tid: String) -> Set<Data> {
        let taskKey = Data(tid.utf8)
        let containers: Set<String> = ["project","session","profile","status","tag","policy_revision","project_context_revision","taxonomy_revision","group","batch","batch_claim","relation","task"]
        var owned = Set(all.filter {$0.project == pid && !containers.contains($0.type) && !MediaRecordRegistry.families.contains($0.type) && $0.type != "storage_hold" && !($0.type == "storage_job" && $0.value["kind"] as? String == Self.ticketObjectDeletionKind) && ($0.value["task_id"] as? String).map {Data($0.utf8) == taskKey} == true}.map(\.key))
        owned.formUnion(all.filter {$0.project == pid && $0.type == "relation" && ($0.value["source_task_id"] as? String).map {Data($0.utf8) == taskKey} == true}.map(\.key))
        let ownerFields = TicketCleanupInventory.ownershipParentFields
        // Index parent ownership once, then walk each child at most once.
        var children: [Data:[Data]] = [:]
        for row in all where row.project == pid && !containers.contains(row.type) && !MediaRecordRegistry.families.contains(row.type) && row.type != "storage_hold" && !(row.type == "storage_job" && row.value["kind"] as? String == Self.ticketObjectDeletionKind) {
            if let other = row.value["task_id"] as? String,Data(other.utf8) != taskKey {continue}
            for field in ownerFields {if let parent = row.value[field] as? String {children[Data(parent.utf8),default:[]].append(row.key)}}
        }
        var work = Array(owned)
        while let parent = work.popLast() {for child in children[parent] ?? [] where owned.insert(child).inserted {work.append(child)}}
        return owned
    }

    func ticketPurgeReferenceGraph(task: JSON,inventory: TicketCleanupInventory) throws -> TicketPurgeReferenceGraph {
        try ticketPurgeReferenceGraph(task:task,all:inventory.rows,cachedTokens:inventory.tokens)
    }

    private func ticketPurgeReferenceGraph(task: JSON,all: [PurgeRow],cachedTokens: [Data:Set<Data>]) throws -> TicketPurgeReferenceGraph {
        let pid = try StoredRecord(task,family:"task").string("project_id"),tid = try StoredRecord(task,family:"task").string("id"),taskKey = Data(tid.utf8)
        let owned = ticketPurgeOwnedKeys(all:all,pid:pid,tid:tid)
        var edgeBudget = 0
        func tokens(_ value: Any, depth: Int = 0) throws -> Set<Data> {
            guard depth <= 64,edgeBudget < 2000000 else {throw CoreError("PURGE_LIMIT","The reference inventory exceeds the safe purge limit. No content was removed.")}
            edgeBudget += 1
            if let s = value as? String {return [Data(s.utf8)]}
            if let a = value as? [Any] {return try a.reduce(into:Set<Data>()) {$0.formUnion(try tokens($1,depth:depth+1))}}
            if let d = value as? JSON {return try d.reduce(into:Set<Data>()) {result,entry in result.insert(Data(entry.key.utf8));result.formUnion(try tokens(entry.value,depth:depth+1))}}
            return []
        }
        var groups: [PurgeRow] = []
        for row in all where row.project == pid && ["group","batch","batch_claim"].contains(row.type) {
            let originalTokens = try cachedTokens[row.key] ?? tokens(row.value)
            guard originalTokens.contains(taskKey) else {continue}
            let value = ticketPurgeGroupValue(row.value,removing:tid)
            groups.append(PurgeRow(id:row.id,type:row.type,project:row.project,value:value))
        }
        let groupValues = Dictionary(uniqueKeysWithValues:groups.map {($0.key,$0.value)})
        var references: [Data:Set<Data>] = [:],relevant = Set<Data>()
        for row in all {
            let bookkeeping = row.type == "storage_job" && row.value["kind"] as? String == Self.ticketObjectDeletionKind
            let refs = bookkeeping ? Set<Data>() : (try groupValues[row.key].map { try tokens($0) } ?? cachedTokens[row.key] ?? tokens(row.value))
            references[row.key] = refs
            if refs.contains(taskKey) || !refs.isDisjoint(with:owned) {relevant.insert(row.key)}
        }
        // Incoming ticket relations always resolve to the ticket tombstone. They
        // do not keep the purged ticket's private content. Other true references
        // retain their shared target and its transitive dependencies.
        var protected = Set<Data>()
        for row in all where row.key != taskKey && !owned.contains(row.key) {protected.formUnion((references[row.key] ?? []).intersection(owned))}
        var pending = Array(protected)
        while let key = pending.popLast() {
            for target in (references[key] ?? []).intersection(owned) where protected.insert(target).inserted {pending.append(target)}
        }
        let removed = all.filter {owned.contains($0.key) && !protected.contains($0.key)}
        let shared = all.filter {protected.contains($0.key)}
        return TicketPurgeReferenceGraph(taskID:taskKey,projectID:Data(pid.utf8),owned:owned,groups:groups,groupValues:groupValues,references:references,relevant:relevant,removed:removed,shared:shared)
    }

    /// One bounded reference inventory per command, never a full-table scan per row.
    /// Unknown references conservatively retain a shared record; they never grant unlink authority.
    func ticketPurgePlan(_ db: Database, task: JSON, inventory: TicketCleanupInventory? = nil,doneEvidence: Bool = false,historyObservation: TicketCleanupEventObservation? = nil,backupObservation: TicketCleanupBackupObservation? = nil,candidateObjects: [JSON]? = nil,mediaAuthorityComplete: Bool? = nil,referenceGraph: TicketPurgeReferenceGraph? = nil,allowSourceCacheEnumeration: Bool = true,manualPurgeBudget: ManualTicketPurgeBudget? = nil) throws -> TicketPurgePlan {
        let pid = (try StoredRecord(task, family: "task").string("project_id")), tid = (try StoredRecord(task, family: "task").string("id")), taskKey = Data(tid.utf8)
        var objects = candidateObjects,scannedOwnership: Set<Data>? = nil
        let inventory = try inventory ?? ticketCleanupInventory(db,task:task,manualPurgeBudget:manualPurgeBudget,objectsForReferences:{rows in
            let owned = self.ticketPurgeOwnedKeys(all:rows,pid:pid,tid:tid)
            scannedOwnership = owned
            if let objects {return objects}
            let candidates = try self.ticketObjectDeletionObjects(db,owned:rows.filter {owned.contains($0.key)}.map {($0.type,$0.value)},allowSourceCacheEnumeration:allowSourceCacheEnumeration,manualPurgeBudget:manualPurgeBudget)
            objects = candidates
            return candidates
        })
        let all = inventory.rows
        func equals(_ value: Any?, _ id: String) -> Bool {(value as? String).map {Data($0.utf8) == Data(id.utf8)} ?? false}
        let preparedGraph = try referenceGraph ?? ticketPurgeReferenceGraph(task:task,inventory:inventory)
        guard preparedGraph.taskID == taskKey,preparedGraph.projectID == Data(pid.utf8) else {throw CoreError("CLEANUP_INVENTORY_LIMIT","A same-ticket cleanup graph is required.")}
        if let scannedOwnership,scannedOwnership != preparedGraph.owned {
            throw CoreError("CLEANUP_INVENTORY_LIMIT","Selected ticket ownership could not be established within the cleanup payload bounds. No content was removed.")
        }
        let owned = preparedGraph.owned,groups = preparedGraph.groups,groupValues = preparedGraph.groupValues,references = preparedGraph.references,relevant = preparedGraph.relevant,removed = preparedGraph.removed,shared = preparedGraph.shared
        let removedKeys = Set(removed.map(\.key))
        func observeEvents() throws -> TicketCleanupEventObservation {
            try ticketCleanupEventObservation(db,tasks:[task],inventories:[tid:inventory],referenceGraphs:[tid:preparedGraph],manualPurgeBudget:manualPurgeBudget)
        }
        let observation = try historyObservation ?? manualPurgeBudget?.measuring("purge_event_observation_ms",observeEvents) ?? observeEvents()
        let events = try observation.events(task:tid,matching:removedKeys.union([taskKey]))
        let counts = removed.reduce(into:[String:Int]()) {$0[$1.type,default:0] += 1}
        let managed = all.filter {owned.contains($0.key) && $0.type == "attachment" && $0.value["mode"] as? String == "managed"}
        var backups = backupObservation?.summaries ?? []
        if backupObservation == nil {
            let cursor = try String.fetchCursor(db,sql:"SELECT json_object('known_at',json_extract(value,'$.known_at'),'created_at',json_extract(value,'$.created_at')) FROM metadata WHERE key LIKE 'backup-generation:%' ORDER BY key")
            while let value = try cursor.next() {
                try autoreleasepool {
                    try manualPurgeBudget?.retain(512 + 4 * value.utf8.count)
                    backups.append(jsonObject(value))
                }
            }
        }
        let relationCount = all.filter {$0.project == pid && $0.type == "relation" && equals($0.value["target_task_id"],tid) && !equals($0.value["source_task_id"],tid)}.count
        // Done cleanup preserves historical records, but their own references
        // are evidence metadata rather than an independent user of those bytes.
        // Purge's shared-history closure (for example a closed batch pointing to
        // its old manifest) must not make every own attachment a byte hold.
        let graph = all.map {row -> JSON in var value = groupValues[row.key] ?? row.value;value["record_type"] = row.type;return value}
        // CL-427: archived media keeps its records through ticket purge. For
        // Done byte cleanup only, its exact handoff history relinquishes its own
        // references; independent media references still protect that closure.
        let byteOwners = try doneEvidence ? owned.union(mediaDoneCleanupHistory(db,task:task).map(\.key)) : owned
        let byteProtected = try doneEvidence ? ticketCleanupProtectedOwners(graph.filter {$0["id"] as? String != tid},owners:byteOwners,tokens:references) : Set<Data>()
        let excluded = doneEvidence ? byteOwners.subtracting(byteProtected) : removedKeys
        let remaining = all.filter {!excluded.contains($0.key) && $0.key != taskKey}.map {row -> JSON in var value = groupValues[row.key] ?? row.value;value["record_type"] = row.type;return value}
        let byteDeletion = try ticketObjectDeletionPlan(db,owned:all.filter {owned.contains($0.key)}.map {($0.type,$0.value)},remaining:remaining,referenceTokens:references,historicalOwners:doneEvidence ? excluded : [],backupObservation:backupObservation,candidateObjects:objects,mediaAuthorityComplete:mediaAuthorityComplete,preserveTicketMedia:doneEvidence,allowSourceCacheEnumeration:allowSourceCacheEnumeration,manualPurgeBudget:manualPurgeBudget)
        let impact: JSON = [
            "task_id": tid, "project_id": pid, "expected_revision": (try StoredRecord(task, family: "task").requiredValue("revision")), "record_counts": counts,
            "removed_record_count": removed.count, "shared_record_count": shared.count, "history_events": events.count, "preserved_relation_count": relationCount,
            "managed_attachment_count":managed.count,"managed_attachment_logical_bytes":managed.reduce(0){$0+int($1.value,"size")},"managed_bytes_deleted":0,"managed_bytes_action":"post_commit_deletion","byte_deletion":byteDeletion.summary,"byte_deletion_objects":byteDeletion.objects,
            "known_backup_count":backups.count,"known_backup_observed_times":backups.compactMap {$0["known_at"] as? String},"known_backup_creation_times":backups.compactMap {$0["created_at"] as? String}]
        let digestBasis: JSON = ["incarnation":incarnation,"task":task,"impact":impact,
            "owned":all.filter {owned.contains($0.key)}.map(\.value),"references":all.filter {relevant.contains($0.key) && !owned.contains($0.key) && $0.key != taskKey}.map(\.value),
            "groups":groups.map(\.value),"events":events.map {["id":$0["id"] as String,"data":jsonObject($0["data"])] as JSON}]
        return TicketPurgePlan(owned:all.filter {owned.contains($0.key)},byteCleanupOwners:all.filter {excluded.contains($0.key)},removed:removed,shared:shared,groups:groups,events:events,byteDeletion:byteDeletion,impact:impact,digest:hash(Data(try jsonString(digestBasis).utf8)))
    }

    /// Compose removals against the current container so two tickets prepared
    /// from one snapshot cannot restore each other's earlier memberships.
    func ticketPurgeGroupValue(_ original: JSON,removing task: String) -> JSON {
        let key = Data(task.utf8)
        func withoutMember(_ value: Any) -> Any? {
            if let text = value as? String {return Data(text.utf8) == key ? nil : text}
            if let values = value as? [Any] {return values.compactMap {withoutMember($0)}}
            if let object = value as? JSON {
                if (object["task_id"] as? String).map({Data($0.utf8) == key}) == true {return nil}
                return object.reduce(into:JSON()) {result,entry in
                    if Data(entry.key.utf8) != key,let value = withoutMember(entry.value) {result[entry.key] = value}
                }
            }
            return value
        }
        var value = original
        for field in ["members","task_ids","tasks","claims","results","submissions","verdicts"] {
            if let members = value[field] {value[field] = withoutMember(members) ?? []}
        }
        return value
    }

    private func ticketPurgeReader() throws -> DatabaseQueue {
        var configuration = Configuration()
        configuration.readonly = true
        configuration.prepareDatabase {db in
            try SchemaMigrations.installStorageCollation(db)
            Self.installTicketSearchFunctions(db)
            try db.execute(sql:"PRAGMA busy_timeout=5000")
        }
        do {return try DatabaseQueue(path:root.appendingPathComponent("checklist.sqlite").path,configuration:configuration)}
        catch {throw CoreError("CLEANUP_READ_LANE_UNAVAILABLE","Permanent ticket removal needs a separate read lane. Retry the purge.")}
    }

    static func ticketPurgeReadVersion(_ reader: DatabaseQueue) throws -> Int64 {
        try reader.unsafeRead {db in
            guard let version = try Int64.fetchOne(db,sql:"PRAGMA data_version") else {throw TicketPurgeSnapshotChanged()}
            return version
        }
    }

    func withManualTicketPurgePreparation<T>(_ p: JSON,_ c: Caller,observeStoragePhase: ((String,TimeInterval) -> Void)? = nil,commit: (PreparedManualTicketPurge?) throws -> T) throws -> T {
        let reader = try ticketPurgeReader()
        defer {try? reader.close()}
        for attempt in 0..<2 {
            do {
                let version = try Self.ticketPurgeReadVersion(reader)
                let prepared = try reader.read {db in
                    try autoreleasepool {try self.prepareManualTicketPurge(db,p,c,reader:reader,version:version,observeStoragePhase:observeStoragePhase)}
                }
                // Avoid taking the writer for a snapshot already known stale.
                try prepared?.validate()
                return try commit(prepared)
            } catch is TicketPurgeSnapshotChanged where attempt == 0 {continue}
            catch is TicketPurgeSnapshotChanged {break}
        }
        throw CoreError("PURGE_PREVIEW_STALE","The store changed during purge preparation. Read a new permanent-removal preview before retrying.")
    }

    private func prepareManualTicketPurge(_ db: Database,_ p: JSON,_ c: Caller,reader: DatabaseQueue,version: Int64,observeStoragePhase: ((String,TimeInterval) -> Void)?) throws -> PreparedManualTicketPurge? {
        try owner(c)
        let command = try text(p,"command_id",max:100)
        // The existing writer transaction owns idempotency and rechecks the
        // receipt. A known command does not need another full observation.
        if try Bool.fetchOne(db,sql:"SELECT EXISTS(SELECT 1 FROM commands WHERE principal=? AND command_id=?)",arguments:[c.principal,command]) == true {return nil}
        let budget = ManualTicketPurgeBudget(observe:observeStoragePhase)
        return try budget.readDeadline.observing(db) {
            let pid = try scope(db,p,c,write:true),task = try self.task(db,p,pid)
            guard !bool(task,"purged") else {throw CoreError("TICKET_PURGED","This ticket was permanently removed. Its remaining reference cannot be edited or restored.")}
            try revision(p,task);try requirePurgeSafe(db,task:task)
            let plan = try budget.measuring("purge_plan_ms") {
                try ticketPurgePlan(db,task:task,allowSourceCacheEnumeration:false,manualPurgeBudget:budget)
            }
            guard try text(p,"preview_digest") == plan.digest else {throw Self.ticketPurgeStalePreview}
            let commands = try budget.measuring("purge_receipt_observation_ms") {
                try ticketPurgeExpiringCommands(db,task:task,plan:plan,budget:budget)
            }
            let writes = try PreparedManualTicketPurge.Writes(plan:plan,commands:commands,budget:budget)
            return .init(plan:plan,writes:writes,reader:reader,version:version)
        }
    }

    private static var ticketPurgeStalePreview: CoreError {
        CoreError("PURGE_PREVIEW_STALE","This ticket or its references changed. Read a new permanent-removal preview before confirming.")
    }

    func taskPurgePreview(_ db: Database,_ p: JSON,_ c: Caller) throws -> JSON {
        try owner(c)
        let budget = ManualTicketPurgeBudget()
        let plan = try budget.readDeadline.observing(db) {
            let pid = try scope(db,p,c),task = try self.task(db,p,pid)
            try revision(p,task);try requirePurgeSafe(db,task:task)
            return try ticketPurgePlan(db,task:task,allowSourceCacheEnumeration:false,manualPurgeBudget:budget)
        }
        return ["preview_id":plan.digest,"digest":plan.digest,"impact":plan.impact,"can_purge":true,"blockers":[],
            "removes":"Permanently removes this ticket's private content and exclusively owned notes, work, requests, reviews and file records. Earlier history rows keep their place with their content cleared. Earlier cached command results are expired.",
            "preserves":"A minimal Purged ticket reference, incoming relations, shared records and other tickets remain. Exclusively owned managed originals, previews and captured-source bytes are queued for verified deletion after commit. Shared and reader-held bytes remain; live-only bytes wait for a completed backup. External originals and workspace files are never deleted. This is not secure erasure.",
            "backup_warning":"Backups and exports made before this purge may contain this ticket. Checklist does not change existing backups or exports; delete those copies yourself if needed. Recorded backup observation times are not guaranteed creation times."]
    }

    func ticketPurgeExpiringCommands(_ db: Database,task: JSON,plan: TicketPurgePlan,budget: ManualTicketPurgeBudget? = .init()) throws -> [Row] {
        let tid = try StoredRecord(task,family:"task").string("id")
        let observation = try ticketPurgeExpiringCommands(db,tasks:[task],plans:[tid:plan],manualPurgeBudget:budget)
        if let error = observation.errors[tid] {throw error}
        return observation.commands[tid] ?? []
    }

    func taskPurge(_ db: Database,_ p: JSON,_ c: Caller, automatic: Bool = false, prepared: TicketPurgePlan? = nil, expiredCommands: [Row]? = nil, preparedWrites: PreparedManualTicketPurge.Writes? = nil, writerDeadline: MaintenanceDeadline? = nil) throws -> JSON {
        try owner(c);let pid = try scope(db,p,c,write:!automatic),task = try self.task(db,p,pid)
        try revision(p,task);try requirePurgeSafe(db,task:task,automatic:automatic)
        let plan = try prepared ?? ticketPurgePlan(db,task:task,allowSourceCacheEnumeration:false)
        guard try text(p,"preview_digest") == plan.digest else {throw Self.ticketPurgeStalePreview}
        let tid = (try StoredRecord(task, family: "task").string("id"))
        // Expiring receipts keeps idempotency ownership/digests but prevents a
        // retry of an earlier create/note/read-modify command returning purged text.
        let expired: Int
        if let preparedWrites {
            // The reader's data version was rechecked inside this transaction.
            // Its selected rowids still identify the exact command receipts.
            try writerDeadline?.check()
            try db.execute(sql:"UPDATE commands SET result=? WHERE rowid IN (SELECT value FROM json_each(?))",
                           arguments:[Self.prunedResult,preparedWrites.commandRows])
            guard db.changesCount == preparedWrites.commandCount else {throw TicketPurgeSnapshotChanged()}
            expired = preparedWrites.commandCount
        } else {
            let receipts = try expiredCommands ?? ticketPurgeExpiringCommands(db,task:task,plan:plan,budget:automatic ? nil : .init())
            for receipt in receipts {
                try writerDeadline?.check()
                try db.execute(sql:"UPDATE commands SET result=? WHERE principal=CAST(? AS TEXT) AND command_id=CAST(? AS TEXT)",arguments:[Self.prunedResult,receipt["cleanup_principal"] as Data,receipt["cleanup_command_id"] as Data])
            }
            expired = receipts.count
        }
        // Retire in-flight operation snapshots before they can publish private
        // replies captured on the other side of this permanent-removal commit.
        try CommandOperationPurgeEpoch.advance(db,project:pid)
        let deletion = try enqueueTicketObjectDeletion(db,project:pid,task:tid,cause:"task_purge",plan:plan.byteDeletion)
        if let preparedWrites {
            for entry in preparedWrites.recordIDsByType {
                try writerDeadline?.check()
                try db.execute(sql:"DELETE FROM records WHERE project_id=CAST(? AS TEXT) AND type=CAST(? AS TEXT) AND id IN (SELECT value FROM json_each(?))",
                               arguments:[Data(pid.utf8),Data(entry.type.utf8),entry.ids])
                guard db.changesCount == entry.count else {throw TicketPurgeSnapshotChanged()}
            }
        } else {
            for row in plan.removed {
                try writerDeadline?.check()
                try db.execute(sql:"DELETE FROM records WHERE id=CAST(? AS TEXT) AND project_id=CAST(? AS TEXT) AND type=CAST(? AS TEXT)",arguments:[Data(row.id.utf8),Data(pid.utf8),Data(row.type.utf8)])
            }
        }
        for group in plan.groups {
            try writerDeadline?.check()
            let current = try record(db,group.id,type:group.type)
            try save(db,revised(ticketPurgeGroupValue(current,removing:tid)),type:group.type)
        }
        let tombstone: JSON = [
            "id": tid, "project_id": pid, "key": (try StoredRecord(task, family: "task").requiredValue("key")), "title": "Purged ticket", "revision": int(task, "revision") + 1,
            "purged": true, "purged_at": now(), "purged_by": automatic ? "system:ticket_cleanup" : c.principal, "trashed": true, "archived": true,
        ]
        try save(db,tombstone,type:"task")
        if let preparedWrites {
            try writerDeadline?.check()
            try db.execute(sql:"UPDATE events SET data='{}' WHERE project_id=CAST(? AS TEXT) AND seq IN (SELECT value FROM json_each(?))",
                           arguments:[Data(pid.utf8),preparedWrites.eventSequences])
            guard db.changesCount == plan.events.count else {throw TicketPurgeSnapshotChanged()}
        } else {
            for row in plan.events {
                try writerDeadline?.check()
                try db.execute(sql:"UPDATE events SET data='{}' WHERE seq=? AND project_id=CAST(? AS TEXT)",arguments:[row["seq"] as Int64,Data(pid.utf8)])
            }
        }
        var counts: JSON = ["removed_records":plan.removed.count,"retained_shared_records":plan.shared.count,"scrubbed_history_events":plan.events.count,"expired_command_results":expired,"managed_bytes_deleted":0]
        if automatic {counts["origin"] = "automatic_cleanup"}
        try event(db,caller:c,project:pid,entity:tid,kind:"task_purged",data:counts)
        return [
            "task": tombstone, "counts": counts, "byte_deletion_receipt_id": (try StoredRecord(deletion, family: "deletion").requiredValue("id")), "byte_deletion": deletion,
            "managed_bytes_action": "pending",
            "warning":
                "Exclusive managed bytes are deleted after commit through the durable byte receipt. "
                    + "Shared, held and live-only bytes, existing backups and exports remain. "
                    + "External originals and workspace files are never deleted.",
        ]
    }
}
