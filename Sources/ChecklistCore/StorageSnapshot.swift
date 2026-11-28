import Foundation
import GRDB

struct StorageSnapshotSource {
    let parent: URL
    let source: URL
    let storeID: String
    let publicationName: String?
    let permit: ArchiveStoragePermit
    init(source: URL, parent: URL, storeID: String, publicationName: String? = nil, permit: ArchiveStoragePermit) throws {
        try permit.requireRoot(source)
        guard UUID(uuidString: storeID) != nil else { throw StorageSnapshotFailure.unsupportedAuthority }
        if let publicationName { guard !publicationName.isEmpty, !publicationName.contains("/"), !publicationName.contains("\0"), publicationName != ".", publicationName != ".." else { throw StorageSnapshotFailure.unsupportedAuthority } }
        self.parent = parent; self.source = source; self.storeID = storeID; self.publicationName = publicationName; self.permit = permit
    }
}

struct StorageSnapshotMaterializedObject: Codable {
    let descriptor: StorageSnapshotObject
    let sha256: String
    let size: Int64
}
struct StorageSnapshotManifest: Codable {
    let format: Int
    let kind: String
    let operationID: String
    let storeID: String
    let sourceRoot: String
    let schema: Int
    let databaseSHA256: String
    let databaseSize: Int64
    let objects: [StorageSnapshotMaterializedObject]
    let unavailable: [StorageSnapshotAbsence]
    let externalReferences: [String]
    var recordFamilies: [String:Int]? = nil
    var tableRows: [String:Int]? = nil
    // Added without changing format 1; older verified generations have no time.
    var capturedAt: String? = nil
    // Earlier generations accepted some historical already-missing outcomes.
    var managedLossProtocol: Int? = nil
}
struct StorageSnapshotReceipt {
    let kind = "checklist-store-snapshot"
    let operationID: UUID
    let manifestSHA256: String
    // No live protected-generation status, SQL completion row or drain attestation.
}

/// Capture runs under the current root's object permit. Native bootstrap must own
/// the supported service singleton before applying a schema change; the SQLite
/// lease alone cannot drain a previous process's filesystem continuation.
enum StorageSnapshot {
    static let kind = "checklist-store-snapshot"
    static func encoded<T: Encodable>(_ value: T) throws -> Data {
        let encoder = JSONEncoder(); encoder.outputFormatting = [.sortedKeys]
        return try encoder.encode(value)
    }
    static func names(_ operation: UUID, publicationName: String? = nil) -> (staging: String, published: String) {
        let suffix = operation.uuidString.lowercased()
        return (".snapshot-staging-" + suffix, publicationName ?? ("snapshot-" + suffix))
    }

    static func build(_ fixture: StorageSnapshotSource, operation: UUID,
                      budget: StorageSnapshotBudget) throws -> StorageSnapshotReceipt {
        do {
            try fixture.permit.requireRoot(fixture.source)
            return try prepareGeneration(source: fixture.source, parentRoot: fixture.parent, storeID: fixture.storeID,
                                         publicationName: fixture.publicationName, operation: operation, budget: budget)()
        }
        catch { throw budget.reporting(error) }
    }

    /// Owner backup holds the crash-released retention barrier across capture,
    /// copying and publication. The ordinary gate is released once that barrier
    /// is published. The backup queue still fences writes through database copy.
    static func buildOnline(source: URL, parent: URL, storeID: String, publicationName: String,
                            operation: UUID, budget: StorageSnapshotBudget, retention: StorageSnapshotRetention) throws -> StorageSnapshotReceipt {
        try retention.requireRoot(source)
        do {
            let finish = try prepareGeneration(source: source, parentRoot: parent, storeID: storeID,
                                               publicationName: publicationName, operation: operation, budget: budget)
            try budget.notify("capture_released")
            return try finish()
        } catch { throw budget.reporting(error) }
    }

    /// The returned continuation touches only immutable source objects and its
    /// owned stage. Callers retain either the exclusive gate or a retention lease.
    private static func prepareGeneration(source: URL, parentRoot: URL, storeID: String, publicationName: String?, operation: UUID,
                                          budget: StorageSnapshotBudget) throws -> () throws -> StorageSnapshotReceipt {
        try budget.check()
        guard budget.pagesPerStep > 0, budget.maximumBytes > 0, budget.maximumObjectBytes > 0,
              budget.maximumObjects > 0, budget.maximumManifestBytes > 0 else { throw StorageSnapshotFailure.limit }
        let parent = try StorageObjectFiles(root: parentRoot,folderAccess:budget.folderAccess), sourceFiles = try StorageObjectFiles(root: source,folderAccess:budget.folderAccess,walkDirectories:true)
        try budget.measureFreeSpace(parentRoot)
        let names = names(operation, publicationName: publicationName), stage = try parent.makeDirectory(names.staging, batchSynchronization: true)
        let intent = ["format": "3", "kind": kind, "operation_id": operation.uuidString.lowercased(), "store_id": storeID, "source_root": source.path]
        let intentData = try encoded(intent)
        let intentSize = try budget.adding(Int64(intentData.count), to: 0)
        try stage.writeNew("intent.json", bytes: intentData)
        // Do not clean staging in a defer. Restart must retain uncertain state.
        var writerConfiguration = Configuration()
        writerConfiguration.prepareDatabase { db in try SchemaMigrations.installStorageCollation(db); try db.execute(sql: "PRAGMA foreign_keys=ON; PRAGMA busy_timeout=50") }
        let capturedAt = try StorageDatabaseCapture.copy(source: source,
            destination: stage.root.appendingPathComponent("database.sqlite"), configuration: writerConfiguration,
            intentSize: intentSize, budget: budget)
        // Retention protects the whole immutable namespace before its
        // inventory is known, including pending imports and recovery objects.
        return {
            // Normalize only the owned copy after releasing the source writer.
            // Backup carries the WAL-format header; read-only reopening requires
            // a self-contained rollback-journal copy. No source PRAGMA changes.
            let destination = try DatabaseQueue(path: stage.root.appendingPathComponent("database.sqlite").path, configuration: writerConfiguration)
            do {
                try destination.writeWithoutTransaction { db in
                    guard try String.fetchOne(db, sql: "PRAGMA journal_mode=DELETE")?.lowercased() == "delete" else { throw StorageSnapshotFailure.incomplete }
                }
                try destination.close()
                try stage.removeClosedCopySharedMemory()
            } catch { try? destination.close(); throw error }
            budget.measurement.metadataBytes = try stage.size("database.sqlite") + intentSize
            budget.measurement.bytes = budget.measurement.metadataBytes
            var readConfiguration = Configuration(); readConfiguration.readonly = true
            readConfiguration.prepareDatabase { db in try SchemaMigrations.installStorageCollation(db); try db.execute(sql: "PRAGMA busy_timeout=50") }
            let copy = try DatabaseQueue(path: stage.root.appendingPathComponent("database.sqlite").path, configuration: readConfiguration)
            let inventory: StorageSnapshotInventory, schema: Int, families: [String:Int], tables: [String:Int]
            do {
                try budget.notify("inventory_started")
                (inventory, schema, families, tables) = try copy.read { db in
                    _ = try SchemaMigrations.inspect(db)
                    let inventory = try StorageSnapshotAuthority.inventory(db,root:source,budget:budget,
                        checkUnsettledOriginal:sourceFiles.regularFileExists,
                        checkManagedLoss:{try ManagedFileLoss.exists(sourceFiles,descriptor:$0)},
                        retainedExists:{try sourceFiles.regularOrLinkExists($0)})
                    return (inventory, try Int.fetchOne(db, sql: "PRAGMA user_version") ?? -1, try recordFamilyCounts(db), try tableCounts(db))
                }
                try copy.close()
                try budget.notify("inventory_finished")
            } catch { try? copy.close(); throw error }
            // Measure the complete closed inventory before expensive durable copies.
            // Lengths are descriptor-relative/no-follow; copy still rehashes and
            // checks identity, expected size and digest independently afterwards.
            var measured = try stage.size("database.sqlite") + intentSize
            var oversized = false
            for object in inventory.objects {
                try budget.check()
                let size: Int64
                if object.kind == "file" {
                    size = try requiredPath(sourceFiles,object.relativePath) {try sourceFiles.size(object.relativePath)}
                    guard object.expectedSize == nil || object.expectedSize == size else { throw StorageSnapshotFailure.sourceChanged }
                    oversized = oversized || size > budget.maximumObjectBytes
                } else { size = Int64(object.linkTarget?.utf8.count ?? 0) }
                let sum = measured.addingReportingOverflow(size)
                guard !sum.overflow else { throw StorageSnapshotFailure.limit }
                measured = sum.partialValue
            }
            budget.measurement.bytes = measured
            budget.measurement.objects = inventory.objects.count
            // Manifest bytes are added below, so this remains a lower bound.
            guard !oversized else { throw budget.capacityFailure("snapshot_object_bytes") }
            guard measured <= budget.maximumBytes else { throw budget.capacityFailure("snapshot_capacity") }
            // CL-340: refuse before copying when the store and margin do not fit the volume.
            try budget.requireFreeSpace(forMeasured: measured)
            // Explicitly flush/close the copied DB before hashing it.
            try stage.synchronizeOwnedFile("database.sqlite")
            let database = try stage.digest("database.sqlite", budget: budget)
            var total = try budget.adding(database.1, to: intentSize)
            try budget.notify("copying_objects")
            var materialized = try StorageSnapshotWork.materialize(inventory.objects,source:sourceFiles,destination:stage,budget:budget,logicalBytesBeforeCopy:total)
            for object in materialized { total = try budget.adding(object.size,to:total) }
            for descriptor in inventory.objects where descriptor.kind == "symlink" {
                try budget.check()
                let observed = try requiredPath(sourceFiles,descriptor.relativePath) {try sourceFiles.linkTarget(descriptor.relativePath)}
                guard let target = descriptor.linkTarget, observed == target,
                      let expected = descriptor.expectedSHA256 else { throw StorageSnapshotFailure.sourceChanged }
                total = try budget.adding(Int64(target.utf8.count), to: total)
                try stage.writeLink("managed/" + descriptor.relativePath, target: target)
                materialized.append(.init(descriptor: descriptor, sha256: expected, size: Int64(target.utf8.count)))
            }
            try sourceFiles.finishWalk()
            try budget.notify("objects_finished")
            let manifest = StorageSnapshotManifest(format: 3, kind: kind, operationID: operation.uuidString.lowercased(),
                storeID: storeID, sourceRoot: source.path, schema: schema, databaseSHA256: database.0,
                databaseSize: database.1, objects: materialized.sorted { $0.descriptor.relativePath < $1.descriptor.relativePath },
                unavailable: inventory.unavailable, externalReferences: inventory.externalReferences, recordFamilies: families,
                tableRows: tables, capturedAt: capturedAt, managedLossProtocol: 1)
            let manifestData = try encoded(manifest)
            budget.measurement.bytes = total + Int64(manifestData.count)
            budget.measurement.lowerBound = false
            budget.measurement.manifestBytes = manifestData.count
            guard manifestData.count <= budget.maximumManifestBytes else { throw budget.capacityFailure("snapshot_manifest_capacity") }
            total = try budget.adding(Int64(manifestData.count), to: total)
            try stage.synchronizeCopiedDirectories(budget: budget)
            try budget.notify("directories_synchronized")
            try budget.check()
            try stage.writeNew("manifest.json", bytes: manifestData)
            try budget.notify("manifest_written")
            let witnessed = try stage.publicationWitness(budget: budget)
            let digest = try verify(stage, operation: operation, budget: budget, stageWitness: witnessed)
            try budget.check()
            // After rename, a flush failure is publication-uncertain; it must
            // never trigger deletion of the published directory or source.
            try budget.notify("before_publish")
            try budget.check()
            try parent.publish(names.staging, as: names.published, verifiedStage: stage) {
                try budget.notify("published_before_parent_flush")
                try budget.check()
            }
            try stage.requirePublicationWitness(witnessed, budget: budget)
            try budget.check()
            try budget.notify("publication_fence_checked")
            try parent.requirePublishedDirectory(names.published, matching: stage)
            return .init(operationID: operation, manifestSHA256: digest)
        }
    }

    static func recordFamilyCounts(_ db: Database) throws -> [String:Int] {
        var counts = Dictionary(uniqueKeysWithValues: EnvelopeFamily.catalog.keys.map {($0,0)})
        for row in try Row.fetchAll(db,sql:"SELECT type,COUNT(*) AS n FROM records GROUP BY type") {
            let type: String = row["type"]
            guard counts[type] != nil else {throw StorageSnapshotFailure.unsupportedAuthority}
            counts[type] = row["n"] as Int
        }
        return counts
    }
    static func tableCounts(_ db: Database) throws -> [String:Int] {
        var counts: [String:Int] = [:]
        for table in ["metadata","records","commands","events","cursors"] {
            counts[table] = try Int.fetchOne(db,sql:"SELECT COUNT(*) FROM " + table) ?? 0
        }
        return counts
    }

    static func reconcile(parent: URL, operation: UUID, publicationName: String? = nil, budget: StorageSnapshotBudget) throws -> StorageSnapshotReceipt {
        do { return try reconcileGeneration(parent: parent, operation: operation, publicationName: publicationName, budget: budget) }
        catch { throw budget.reporting(error) }
    }

    private static func reconcileGeneration(parent: URL, operation: UUID, publicationName: String?, budget: StorageSnapshotBudget) throws -> StorageSnapshotReceipt {
        let name = names(operation, publicationName: publicationName).published
        let published = try StorageObjectFiles(root: parent.appendingPathComponent(name, isDirectory: true),folderAccess:budget.folderAccess)
        let digest = try verify(published, operation: operation, budget: budget)
        let containingDirectory = try StorageObjectFiles(root: parent,folderAccess:budget.folderAccess)
        // Readability cannot establish the rename's required durability barrier.
        // Retry that barrier even when recovering a previously uncertain result.
        try containingDirectory.synchronizePublicationDirectory {
            try budget.notify("reconcile_before_parent_flush")
            try budget.check()
        }
        try budget.check()
        try containingDirectory.requirePublishedDirectory(name, matching: published)
        return .init(operationID: operation, manifestSHA256: digest)
    }

    /// An explicit same-command retry may finish a fully verified stage. A
    /// partial owned stage is retained under a unique incomplete name before
    /// rebuilding; neither original data nor a completed generation is deleted.
    static func resumeStaging(parent: URL, operation: UUID, publicationName: String, budget: StorageSnapshotBudget) throws -> StorageSnapshotReceipt? {
        let containing = try StorageObjectFiles(root:parent,folderAccess:budget.folderAccess)
        let stageName = names(operation).staging
        let stage = try StorageObjectFiles(root:parent.appendingPathComponent(stageName,isDirectory:true),folderAccess:budget.folderAccess)
        let digest: String
        let witnessed: [Data: StorageFileDigestIdentity]
        do {
            witnessed = try stage.publicationWitness(budget: budget)
            digest = try verify(stage,operation:operation,budget:budget,stageWitness:witnessed)
        } catch {
            // IO/permission/full-volume failures may be transient; retaining the
            // stage is safe and the explicit retry can create a fresh attempt.
            try budget.check()
            let quarantine = ".snapshot-incomplete-" + operation.uuidString.lowercased() + "-" + UUID().uuidString.lowercased()
            try containing.publish(stageName,as:quarantine)
            return nil
        }
        // A previous attempt may have ended during the commit barrier. Redo
        // the root-entry fsync and full-device barrier before publication.
        try stage.synchronizePublicationDirectory()
        try stage.synchronizeOwnedFile("manifest.json")
        try budget.check()
        try containing.publish(stageName, as: publicationName, verifiedStage: stage) {
            try budget.notify("published_before_parent_flush")
            try budget.check()
        }
        try stage.requirePublicationWitness(witnessed, budget: budget)
        try budget.check()
        try budget.notify("publication_fence_checked")
        try containing.requirePublishedDirectory(publicationName, matching: stage)
        return .init(operationID: operation, manifestSHA256: digest)
    }

    private static func requiredPath<T>(_ files: StorageObjectFiles, _ path: String, _ read: () throws -> T) throws -> T {
        do {return try read()}
        catch {
            let code: Int32?
            if let failure = error as? StorageSnapshotFailure, case .systemCall(let system) = failure {
                code = system.code
            } else {code = ((error as? CoreError)?.details["posix_errno"] as? NSNumber)?.int32Value}
            guard code == ENOENT else {throw error}
            throw StorageSnapshotFailure.failed("fstatat",path:path,root:files.root.path,code:ENOENT)
        }
    }

    static func verify(_ files: StorageObjectFiles, operation: UUID, budget: StorageSnapshotBudget,
                       stageWitness: [Data: StorageFileDigestIdentity]? = nil) throws -> String {
        try budget.notify("verify_started")
        try budget.check()
        let manifestSize = try files.size("manifest.json")
        budget.measurement.manifestBytes = Int(manifestSize)
        guard manifestSize <= budget.maximumManifestBytes else { throw budget.capacityFailure("snapshot_manifest_capacity") }
        let manifestData = try files.read("manifest.json", maximum: budget.maximumManifestBytes)
        try autoreleasepool {
            guard let shape = try JSONSerialization.jsonObject(with: manifestData) as? [String: Any], Set(shape.keys).subtracting(["recordFamilies","tableRows","capturedAt","managedLossProtocol"]) == [
                "format", "kind", "operationID", "storeID", "sourceRoot", "schema", "databaseSHA256", "databaseSize", "objects", "unavailable", "externalReferences"
            ] else { throw StorageSnapshotFailure.incomplete }
        }
        try budget.check()
        let manifest = try JSONDecoder().decode(StorageSnapshotManifest.self, from: manifestData)
        guard manifest.managedLossProtocol == nil || manifest.managedLossProtocol == 1 else {throw StorageSnapshotFailure.incomplete}
        guard [1, 2, 3].contains(manifest.format), manifest.kind == kind, manifest.operationID == operation.uuidString.lowercased(),
              UUID(uuidString: manifest.storeID) != nil, (0...SchemaMigrations.currentSchema).contains(manifest.schema), manifest.objects.count <= budget.maximumObjects else { throw StorageSnapshotFailure.incomplete }
        if let capturedAt = manifest.capturedAt {
            guard capturedAt.utf8.count <= 40,ISO8601DateFormatter().date(from:capturedAt) != nil else {throw StorageSnapshotFailure.incomplete}
        }
        let intentData = try files.read("intent.json", maximum: 1024)
        let intent = try JSONDecoder().decode([String: String].self, from: intentData)
        guard intent == ["format": String(manifest.format), "kind": kind, "operation_id": manifest.operationID, "store_id": manifest.storeID, "source_root": manifest.sourceRoot] else { throw StorageSnapshotFailure.incomplete }
        try budget.notify("verify_manifest_loaded")
        let database = try files.digest("database.sqlite", budget: budget)
        try budget.notify("verify_database_hashed")
        guard database == (manifest.databaseSHA256, manifest.databaseSize) else { throw StorageSnapshotFailure.sourceChanged }
        var readConfiguration = Configuration(); readConfiguration.readonly = true
        readConfiguration.prepareDatabase { try SchemaMigrations.installStorageCollation($0) }
        let copy = try DatabaseQueue(path: files.root.appendingPathComponent("database.sqlite").path, configuration: readConfiguration)
        let required: StorageSnapshotInventory
        let inventoryFiles = try StorageObjectFiles(copying:files)
        budget.measurement.metadataBytes = database.1 + Int64(intentData.count) + Int64(manifestData.count)
        budget.measurement.bytes = budget.measurement.metadataBytes
        do {
            required = try copy.read { db in
                _ = try SchemaMigrations.inspect(db)
                // Additive registered families can be absent from older manifests
                // only when they contain zero rows. Nonzero counts remain exact.
                if let counts = manifest.recordFamilies { guard counts.filter({$0.value != 0}) == (try recordFamilyCounts(db)).filter({$0.value != 0}) else {throw StorageSnapshotFailure.incomplete} }
                if let counts = manifest.tableRows { guard counts == (try tableCounts(db)) else {throw StorageSnapshotFailure.incomplete} }
                guard try Int.fetchOne(db, sql: "PRAGMA user_version") == manifest.schema else { throw StorageSnapshotFailure.incomplete }
                let sourceRoot = URL(fileURLWithPath: manifest.sourceRoot, isDirectory: true)
                return try StorageSnapshotAuthority.inventory(db,root:sourceRoot,budget:budget,
                    objectRoot:files.root.appendingPathComponent("managed"),
                    permitLegacyUnknownAbsence:manifest.managedLossProtocol == nil,
                    checkManagedLoss:{try ManagedFileLoss.exists(inventoryFiles,descriptor:$0,relativePath:"managed/" + $0.relativePath)}) {relative in
                    let path = "managed/" + relative
                    // Only fresh owned stages have this exact no-follow listing.
                    // Publication rechecks its identity after hashing and rename.
                    // A miss still needs the normal lookup and alias/error rules.
                    if let stageWitness, stageWitness[Data(path.utf8)] != nil { return true }
                    return try inventoryFiles.regularOrLinkExists(path)
                }
            }
            try inventoryFiles.finishWalk()
            try copy.close()
        } catch { try? copy.close(); throw error }
        try budget.notify("verify_inventory_finished")
        guard manifest.objects.map(\.descriptor).sorted(by: { $0.relativePath < $1.relativePath }) == required.objects,
              manifest.unavailable == required.unavailable, manifest.externalReferences == required.externalReferences else { throw StorageSnapshotFailure.incomplete }
        var paths: Set<String> = ["intent.json", "manifest.json", "database.sqlite"]
        var total = try budget.adding(database.1, to: 0)
        total = try budget.adding(Int64(intentData.count), to: total)
        total = try budget.adding(Int64(manifestData.count), to: total)
        // The inventory reconstructed from the captured database has already
        // validated the graph, including every exact unavailable target.
        for object in manifest.objects {
            let path = "managed/" + object.descriptor.relativePath
            _ = try StorageObjectFiles.parts(path)
            guard paths.insert(path).inserted else { throw StorageSnapshotFailure.incomplete }
        }
        total = try budget.adding(StorageSnapshotWork.verifyObjects(manifest.objects,files:files,prefix:"managed/",budget:budget),to:total)
        try budget.notify("verify_objects_finished")
        guard try files.listedFiles(budget: budget) == paths else { throw StorageSnapshotFailure.incomplete }
        budget.measurement.bytes = total
        budget.measurement.objects = manifest.objects.count
        budget.measurement.lowerBound = false
        try budget.check()
        try budget.notify("verify_finished")
        return StorageObjectFiles.sha(manifestData)
    }
}
