import ChecklistOwner
import ChecklistTransport
import Observation
import SwiftUI

@MainActor @Observable
public final class OwnerInboxModel {
    private(set) var status = InboxStatus.open
    private(set) var entries: [InboxEntry] = []
    private(set) var mediaHistory: [InboxEntry] = []
    private(set) var searchText = ""
    private(set) var matches: Int?
    public private(set) var count: Int?
    private(set) var next: String?
    private(set) var issue: String?
    private(set) var scopeRefused = false
    private(set) var loading = true
    public private(set) var refreshID = UUID()
    private(set) var revokedProjects: Set<OpaqueID> = []
    private var isOpen = false
    @ObservationIgnored private var readID = UUID()

    let namespace: String?

    public init(windowID: UUID? = nil) { namespace = windowID?.uuidString }

    var searchTerm: String? {
        let term = searchText.trimmingCharacters(in: .whitespacesAndNewlines)
        return term.isEmpty ? nil : term
    }

    public func setOpen(_ open: Bool) {
        guard isOpen != open else { return }
        isOpen = open
        if open { invalidate() }
        else { clearPage() }
    }

    func allows(_ entry: InboxEntry) -> Bool {
        entry.id.project.opaqueID.map { !revokedProjects.contains($0) } ?? true
    }

    func keepsSelection(_ entry: InboxEntry) -> Bool {
        guard !scopeRefused, allows(entry) else { return false }
        guard entry.id.kind == .request || entry.id.kind == .review else { return true }
        guard status == .open || status == .snoozed, !loading, issue == nil else { return true }
        return entries.contains(where: { $0.id == entry.id }) || next != nil
    }

    public func beginReconciliation(bootstrap: Bool, changes: [ResourceInvalidation],
                             generation: ReconciliationGeneration) throws -> Bool {
        guard bootstrap || !changes.isEmpty else { return false }
        try generation.publish {
            readID = UUID()
            let revoked = changes.filter {
                $0.kind == "grant_revoked" || $0.kind == "scope_revoked"
            }.compactMap { $0.projectID.opaqueID }
            if bootstrap && entries.isEmpty && count == nil { clearPage() }
            if !revoked.isEmpty {
                revokedProjects.formUnion(revoked)
                entries = entries.filter(allows)
                mediaHistory = mediaHistory.filter(allows)
                count = nil
                next = nil
                loading = true
            } else if count == nil {
                loading = true
            }
        }
        return true
    }

    func select(_ status: InboxStatus) {
        guard self.status != status else { return }
        self.status = status
        clearPage()
        invalidate()
    }

    func search(_ text: String) {
        guard searchText.opaqueID != text.opaqueID else { return }
        let previous = searchTerm
        searchText = text
        guard searchTerm.opaqueID != previous.opaqueID else { return }
        clearPage()
        issue = nil
        invalidate()
    }

    private func clearPage() {
        entries = []
        mediaHistory = []
        next = nil
        matches = nil
    }

    public func invalidate() {
        readID = UUID()
        refreshID = UUID()
        loading = true
    }

    public func clear(resetScope: Bool = false) {
        readID = UUID()
        isOpen = false
        clearPage()
        count = nil
        issue = nil
        if resetScope {
            revokedProjects = []
            scopeRefused = false
        }
    }

    public func read(using client: ChecklistClient, more: Bool = false, generation: ReconciliationGeneration? = nil) async throws {
        let status = self.status
        let cursor = more ? next : nil
        let text = isOpen ? searchTerm : nil
        guard !more || (isOpen && cursor != nil && !loading) else { return }
        let id = UUID()
        readID = id
        loading = true
        do {
            if generation == nil, text != nil, !more { try await Task.sleep(for: .milliseconds(160)) }
            try validateRead(id)
            let (page, reset) = try await readPage(using: client, status: status, cursor: cursor, text: text)
            try validateRead(id)
            let append = !reset && cursor != nil
            let globalCount = try await inboxCount(using: client, search: text, page: page, append: append)
            let (history, historyIssue) = text == nil
                ? try await receiptHistory(using: client, status: status, append: append) : ([], nil)
            try validateRead(id)
            let combined = try validatedEntries(for: page, status: status, append: append)
            try publish(in: generation) {
                publishPage(page, entries: combined, history: history, count: globalCount,
                            issue: reset ? "The inbox changed. Showing the first page." : historyIssue)
            }
        } catch is CancellationError {
            try checkReadCancellation(in: generation)
        } catch {
            try publishReadFailure(error, readID: id, in: generation)
        }
    }

    /// The row can stand on a later page. Reads on until the list holds it, or ends, or shows something else.
    func reach(_ row: RequestTarget, using client: ChecklistClient) async {
        while !Task.isCancelled, isOpen, status == .open, searchTerm == nil {
            if entries.contains(where: { let item = RequestTarget($0); return item.project == row.project && item.request == row.request }) { return }
            if loading { try? await Task.sleep(for: .milliseconds(20)) }
            else if next != nil, issue == nil { try? await read(using: client, more: true) }
            else { return }
        }
    }

    private func publishPage(_ page: OwnerInboxPage?, entries: [InboxEntry], history: [InboxEntry], count: Int?, issue: String?) {
        if isOpen {
            self.entries = entries
            mediaHistory = history.filter(allows)
            next = page?.next
            matches = page?.total
        }
        self.count = count
        self.issue = issue
        scopeRefused = false
        loading = false
    }

    private func validateRead(_ id: UUID) throws {
        try Task.checkCancellation()
        guard readID == id else { throw ClientError.stale }
    }

    private func checkReadCancellation(in generation: ReconciliationGeneration?) throws {
        try Task.checkCancellation()
        if generation != nil { throw ClientError.stale }
    }

    private func readPage(
        using client: ChecklistClient, status: InboxStatus, cursor: String?, text: String?
    ) async throws -> (OwnerInboxPage?, reset: Bool) {
        do { return (try await loadPage(using: client, status: status, cursor: cursor, text: text), false) }
        catch ClientError.refused(_, "CURSOR_RESET") where cursor != nil {
            return (try await loadPage(using: client, status: status, cursor: nil, text: text), true)
        }
    }

    private func loadPage(using client: ChecklistClient, status: InboxStatus, cursor: String?, text: String?) async throws -> OwnerInboxPage? {
        do { return try await .read(client, status: status, cursor: cursor, namespace: namespace, text: text) }
        catch let error as ClientError where text != nil && error.isUnavailableProjection { return nil }
    }

    private func inboxCount(using client: ChecklistClient, search: String?, page: OwnerInboxPage?, append: Bool) async throws -> Int? {
        if search == nil { return page?.actionableCount }
        if append, let count { return count }
        return try await OwnerInboxPage.count(client, namespace: namespace)
    }

    private func receiptHistory(
        using client: ChecklistClient, status: InboxStatus, append: Bool
    ) async throws -> ([InboxEntry], String?) {
        guard status == .answered, isOpen, !append else { return (mediaHistory, nil) }
        do { return (try await MediaDecisionHistory.entries(using: client), nil) }
        catch is CancellationError { throw CancellationError() }
        catch { return ([], "Couldn’t load saved media receipts.") }
    }

    private func validatedEntries(for page: OwnerInboxPage?, status: InboxStatus, append: Bool) throws -> [InboxEntry] {
        guard let page else { return [] }
        let combined = append ? entries + page.entries : page.entries
        let expected = page.total ?? (status == .open ? page.actionableCount : nil)
        guard !append || (page.total == nil ? count == page.actionableCount : matches == page.total),
              combined.allSatisfy(allows), Set(combined.map(\.id)).count == combined.count,
              expected.map({ page.next == nil ? combined.count == $0 : combined.count < $0 }) != false else {
            throw ClientError.invalidResponse
        }
        return combined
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
            if !retry { clearPage() }
            count = nil
            next = nil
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
