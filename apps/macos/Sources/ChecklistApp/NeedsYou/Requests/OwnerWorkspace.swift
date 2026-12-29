import ChecklistOwner
import ChecklistTransport
import Foundation
import Observation

@MainActor @Observable
public final class OwnerInboxModel {
    public private(set) var count: Int?
    public private(set) var refreshID = UUID()
    private(set) var mediaHistory: [InboxEntry] = []
    private(set) var issue: String?
    private(set) var loading = true
    private var scopeRefused = false
    private var revokedProjects: Set<OpaqueID> = []
    private var readingReceipts = false
    @ObservationIgnored private var readID = UUID()

    let namespace: String?

    public init(windowID: UUID? = nil) { namespace = windowID?.uuidString }

    func showReceipts(_ visible: Bool) {
        readingReceipts = visible
        if visible { invalidate() }
        else { mediaHistory = [] }
    }

    func allows(_ project: String, visible: Set<OpaqueID>) -> Bool {
        !scopeRefused && !revokedProjects.contains(project.opaqueID) && visible.contains(project.opaqueID)
    }

    public func beginReconciliation(bootstrap: Bool, changes: [ResourceInvalidation],
                                    generation: ReconciliationGeneration) throws -> Bool {
        guard bootstrap || !changes.isEmpty else { return false }
        let revoked = revokedProjects(in: changes)
        let relevant = bootstrap || !revoked.isEmpty || count == nil || issue != nil ||
            changes.contains { ProjectionInvalidationRules.changesOwnerInbox($0, includesMedia: readingReceipts) }
        guard relevant else { return false }
        try generation.publish {
            readID = UUID()
            applyRevokedProjects(revoked)
            if count == nil && !loading { loading = true }
        }
        return true
    }

    private func revokedProjects(in changes: [ResourceInvalidation]) -> [OpaqueID] {
        changes.filter { $0.kind == "grant_revoked" || $0.kind == "scope_revoked" }.compactMap { $0.projectID.opaqueID }
    }

    private func applyRevokedProjects(_ revoked: [OpaqueID]) {
        guard !revoked.isEmpty else { return }
        revokedProjects.formUnion(revoked)
        let filtered = mediaHistory.filter(keepsReceipt)
        if mediaHistory != filtered { mediaHistory = filtered }
        if count != nil { count = nil }
    }

    public func invalidate() {
        readID = UUID()
        refreshID = UUID()
        if !loading { loading = true }
    }

    public func clear(resetScope: Bool = false) {
        readID = UUID()
        if !mediaHistory.isEmpty { mediaHistory = [] }
        if count != nil { count = nil }
        if issue != nil { issue = nil }
        if resetScope {
            if !revokedProjects.isEmpty { revokedProjects = [] }
            if scopeRefused { scopeRefused = false }
        }
    }

    /// The page owns search and paging. Only the global badge and any open local receipts
    /// participate in the window's native stream reconciliation.
    public func read(using client: ChecklistClient, generation: ReconciliationGeneration? = nil) async throws {
        let id = UUID()
        readID = id
        if count == nil && !loading { loading = true }
        do {
            try validateRead(id)
            let count = try await OwnerInboxPage.count(client, namespace: namespace)
            try validateRead(id)
            let (history, warning) = try await receiptHistory(using: client)
            try validateRead(id)
            let nextHistory = readingReceipts ? history : []
            try publish(in: generation) {
                if self.count != count { self.count = count }
                if mediaHistory != nextHistory { mediaHistory = nextHistory }
                if issue != warning { issue = warning }
                if scopeRefused { scopeRefused = false }
                if loading { loading = false }
            }
        } catch is CancellationError {
            try Task.checkCancellation()
            if generation != nil { throw ClientError.stale }
        } catch {
            try publishReadFailure(error, readID: id, in: generation)
        }
    }

    private func validateRead(_ id: UUID) throws {
        try Task.checkCancellation()
        guard readID == id else { throw ClientError.stale }
    }

    private func keepsReceipt(_ entry: InboxEntry) -> Bool {
        guard let project = entry.id.project else { return false }
        return !revokedProjects.contains(project.opaqueID)
    }

    private func receiptHistory(using client: ChecklistClient) async throws -> ([InboxEntry], String?) {
        guard readingReceipts else { return ([], nil) }
        do {
            let entries = try await MediaDecisionHistory.entries(using: client)
            return (entries.filter(keepsReceipt), nil)
        } catch is CancellationError { throw CancellationError() }
        catch { return ([], "Couldn’t load saved media receipts.") }
    }

    private func publishReadFailure(
        _ error: any Error, readID id: UUID, in generation: ReconciliationGeneration?
    ) throws {
        guard readID == id else {
            // A newer foreground read may still fail. Replay the event until it can be applied.
            if generation != nil { throw ClientError.stale }
            return
        }
        let failure = WatchIssue(error)
        let retry = generation != nil && failure == .stale
        try? publish(in: generation) {
            if !retry { mediaHistory = [] }
            count = nil
            issue = failure.title
            if failure == .denied { scopeRefused = true }
            loading = false
        }
        if retry { throw error }
    }

    private func publish(in generation: ReconciliationGeneration?, _ change: () -> Void) throws {
        if let generation { try generation.publish(change) }
        else { change() }
    }
}
