import Foundation
import GRDB
import Darwin

extension CommandRouter {
    /// A definite failed command must not leave a manifest-bearing directory
    /// advertised as a completed backup. Unknown SQL/publication outcomes keep
    /// their original location for reconciliation; no earlier copy is removed.
    func quarantineFailedBackupPublication(params: JSON,caller: Caller,error: Error,retention: StorageSnapshotRetention) {
        if let failure = error as? CoreError {
            let namedMissing = failure.code == "BACKUP_IO_ERROR" && failure.details["reason"] as? String == "file_missing"
            guard namedMissing || ["BACKUP_DEADLINE_EXCEEDED","BACKUP_CAPACITY_EXCEEDED"].contains(failure.code) else {return}
        } else if let failure = error as? StorageSnapshotFailure {
            switch failure {case .deadline,.canceled,.io,.systemCall,.incomplete,.sourceChanged:break;default:return}
        } else {return}
        guard let command = params["command_id"] as? String else {return}
        let watchdog = ServiceHoldWatchdog.shared
        var leaseHold: UInt64?
        defer {watchdog.end(leaseHold)}
        do {
            // The capture lease orders this read against backup commit/replay and
            // retirement. The snapshot's manifest lease fences proof and restore.
            try retention.requireRoot(root)
            try requireNamedStoreRoot()
            let key = try pendingStorageCommandKey(principal:caller.principal,command:command)
            let digest = hash(Data(("backup_create" + (try jsonString(params))).utf8))
            let intent: (operation: String, store: String)? = try readOnMaintenanceConnection {db in
                guard let raw = try String.fetchOne(db,sql:"SELECT value FROM metadata WHERE key=?",arguments:[key]),
                      let identityRaw = try String.fetchOne(db,sql:"SELECT value FROM metadata WHERE key='store_identity'") else {return nil}
                let identity = try StoreIdentityReceipt.decode(Data(identityRaw.utf8))
                let pending = jsonObject(raw)
                guard identity.incarnation == incarnation,pending["kind"] as? String == "backup_create",
                      pending["intent_digest"] as? String == digest,
                      let operation = pending["operation_id"] as? String,UUID(uuidString:operation) != nil,
                      try Int.fetchOne(db,sql:"SELECT 1 FROM metadata WHERE key=?",arguments:["backup-generation:" + operation]) == nil else {return nil}
                return (operation,identity.logical_store_id)
            }
            guard let intent else {return}
            try requireNamedStoreRoot()
            let operation = intent.operation
            let destination: URL
            if caller.isOwner,let path = params["path"] as? String {destination = URL(fileURLWithPath:path).standardizedFileURL}
            else {
                let label = params["qualification_name"] as? String ?? ""
                destination = root.appendingPathComponent("backups/" + (label.isEmpty ? "" : "qualification-" + label + "/") + "snapshot-" + command.lowercased())
            }
            // Legacy pending commands could publish over managed paths.
            guard try permitsStorageBackupPublication(destination) else {return}
            let parent = try StorageObjectFiles(root:destination.deletingLastPathComponent())
            var destinationInfo = stat()
            guard fstatat(parent.descriptor,destination.lastPathComponent,&destinationInfo,AT_SYMLINK_NOFOLLOW) == 0,
                  destinationInfo.st_mode & S_IFMT == S_IFDIR else {return}
            let use = try StorageBackupUseLease(root:destination,exclusive:true)
            leaseHold = watchdog.begin(resource:"snapshot_lease",work:"backup_publication_quarantine")
            defer {withExtendedLifetime(use) {}}
            let bytes = try use.files.read("manifest.json",maximum:StorageSnapshotBudget.manifestByteLimit)
            let manifest = try JSONDecoder().decode(StorageSnapshotManifest.self,from:bytes)
            guard manifest.operationID == operation,manifest.storeID.utf8.elementsEqual(intent.store.utf8),
                  manifest.sourceRoot.utf8.elementsEqual(root.path.utf8) else {return}
            try requireNamedStoreRoot()
            try use.requireCurrent()
            try parent.requirePublishedDirectory(destination.lastPathComponent,matching:use.files)
            let marker: JSON = ["state":"failed","operation_id":operation,"manifest_sha256":hash(bytes),"error_code":(error as? CoreError)?.code ?? String(describing:error),"recorded_at":now()]
            if try !use.files.regularOrLinkExists(".backup-failed.json") {try use.files.writeNew(".backup-failed.json",bytes:Data((try jsonString(marker)).utf8))}
            try parent.publish(destination.lastPathComponent,as:".snapshot-failed-" + operation + "-" + uuid(),verifiedStage:use.files)
        } catch {
            // The original error remains truthful. A failed best-effort marker
            // never permits deletion, a fabricated completion, or a competing UUID.
            fputs("Failed backup publication could not be quarantined; retained for reconciliation.\n",stderr)
        }
    }
}
