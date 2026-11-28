import Foundation
import os

/// Failed worker ranges publish an advisory, process-local observation. Only
/// the background lane waits for admission. Failed reads keep no command result.
final class ManagedOriginalAvailability: @unchecked Sendable {
    private struct Basis: Hashable {
        let project: Data
        let attachment: Data
        let revision: Int
        let path: Data
        let sha256: Data?
        let principal: Data
        let generation: Data?

        init(_ observation: ManagedOriginalReadFailure, caller: Caller, generation: String?) {
            project = Data(observation.projectID.utf8)
            attachment = Data(observation.attachmentID.utf8)
            revision = observation.revision
            path = Data(observation.path.utf8)
            sha256 = observation.sha256.map { Data($0.utf8) }
            principal = Data(caller.principal.utf8)
            self.generation = generation.map { Data($0.utf8) }
        }
    }

    private struct Pending {
        let basis: Basis
        let observation: ManagedOriginalReadFailure
        let caller: Caller
        let generation: String?
    }

    private let queue = DispatchQueue(label:"org.checklist.managed-original-availability",qos:.utility,autoreleaseFrequency:.workItem)
    private let logger = Logger(subsystem:"org.checklist.coordination",category:"managed-original-availability")
    private let lock = NSLock()
    private var pending: [Pending] = []
    private var pendingBases: Set<Basis> = []
    private var closed = false
    private static let capacity = 1024

    var hasPending: Bool { lock.withLock { !pending.isEmpty } }

    func submit(_ observation: ManagedOriginalReadFailure, caller: Caller, authorizationGeneration: String?, router: CommandRouter) {
        guard observation.wasAvailable else { return }
        let basis = Basis(observation,caller:caller,generation:authorizationGeneration)
        let start = lock.withLock { () -> Bool? in
            guard !closed, !pendingBases.contains(basis) else { return false }
            guard pending.count < Self.capacity else { return nil }
            let start = pending.isEmpty
            pendingBases.insert(basis)
            pending.append(Pending(basis:basis, observation:observation, caller:caller, generation:authorizationGeneration))
            return start
        }
        guard let start else {
            logger.error("Deferred original availability observation capacity reached")
            return
        }
        if start { schedule(router,retryDelay:0) }
    }

    private func schedule(_ router: CommandRouter, retryDelay: Int) {
        queue.asyncAfter(deadline:.now() + .milliseconds(retryDelay)) { [weak self, weak router] in
            guard let self, let router else { return }
            self.applyNext(router,retryDelay:retryDelay)
        }
    }

    private func applyNext(_ router: CommandRouter, retryDelay: Int) {
        guard let entry = lock.withLock({pending.first}) else { return }
        if !apply(entry,router:router) {
            // Foreground writer/gate work, backup capture, and storage drain
            // take priority. Retrying acquires no resource between attempts.
            schedule(router,retryDelay:min(max(50,retryDelay * 2),1000))
            return
        }
        let more = lock.withLock {
            guard !closed else { return false }
            pending.removeFirst()
            pendingBases.remove(entry.basis)
            return !pending.isEmpty
        }
        if more { schedule(router,retryDelay:0) }
    }

    private func apply(_ entry: Pending, router: CommandRouter) -> Bool {
        do {
            let lease = try router.storageAdmission.acquire()
            defer { lease.finish() }
            return try router.withMaintenanceGateAndWriter(label:"managed_original_availability") { db,_,deadline in
                try router.persistManagedAttachmentReadFailure(db,observation:entry.observation,caller:entry.caller,
                    authorizationGeneration:entry.generation,deadline:deadline)
                return true
            } ?? false
        } catch let error as CoreError where error.code == "STORAGE_DRAINING" {
            return false
        } catch let error as CoreError where ["NOT_FOUND","FORBIDDEN","CONNECTION_REVOKED","RECIPIENT_CHANGED","ROOT_MISMATCH"].contains(error.code) {
            // The original attachment or authority is no longer current.
            return true
        } catch {
            logger.error("Could not record deferred original availability")
            return true
        }
    }

    func close() {
        lock.withLock {
            closed = true
            pending.removeAll()
            pendingBases.removeAll()
        }
        queue.sync {}
    }
}
