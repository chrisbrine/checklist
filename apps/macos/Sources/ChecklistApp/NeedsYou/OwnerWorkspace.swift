import ChecklistTransport
import Observation
import SwiftUI

extension NoteSubject: Identifiable {}

@MainActor @Observable
public final class OwnerInboxModel {
    private(set) var status = InboxStatus.open
    private(set) var entries: [InboxEntry] = []
    private(set) var mediaHistory: [InboxEntry] = []
    public private(set) var count: Int?
    private(set) var next: String?
    private(set) var issue: String?
    private(set) var loading = true
    public private(set) var refreshID = UUID()
    private(set) var revokedProjects: Set<OpaqueID> = []
    private var isOpen = false
    @ObservationIgnored private var readID = UUID()

    let namespace: String?

    public init(windowID: UUID? = nil) { namespace = windowID?.uuidString }


    public func setOpen(_ open: Bool) {
        guard isOpen != open else { return }
        isOpen = open
        if open { invalidate() }
        else {
            entries = []
            mediaHistory = []
            next = nil
        }
    }

    func allows(_ entry: InboxEntry) -> Bool {
        entry.id.project.opaqueID.map { !revokedProjects.contains($0) } ?? true
    }

    public func beginReconciliation(bootstrap: Bool, changes: [ResourceInvalidation],
                             generation: ReconciliationGeneration) throws -> Bool {
        guard bootstrap || !changes.isEmpty else { return false }
        try generation.publish {
            readID = UUID()
            count = nil
            next = nil
            loading = true
            if bootstrap {
                entries = []
                mediaHistory = []
            }
            revokedProjects.formUnion(changes.filter {
                $0.kind == "grant_revoked" || $0.kind == "scope_revoked"
            }.compactMap { $0.projectID.opaqueID })
            entries = entries.filter(allows)
            mediaHistory = mediaHistory.filter(allows)
        }
        return true
    }

    func select(_ status: InboxStatus) {
        guard self.status != status else { return }
        self.status = status
        entries = []
        mediaHistory = []
        next = nil
        invalidate()
    }

    public func invalidate() {
        readID = UUID()
        refreshID = UUID()
        loading = true
    }

    public func clear(resetScope: Bool = false) {
        readID = UUID()
        isOpen = false
        entries = []
        mediaHistory = []
        count = nil
        next = nil
        issue = nil
        if resetScope { revokedProjects = [] }
    }

    public func read(using client: ChecklistClient, more: Bool = false, generation: ReconciliationGeneration? = nil) async throws {
        let status = self.status
        let cursor = more ? next : nil
        guard !more || (isOpen && cursor != nil && !loading) else { return }
        let id = UUID()
        readID = id
        loading = true
        do {
            let (page, reset) = try await readPage(using: client, status: status, cursor: cursor)
            let append = !reset && cursor != nil
            let (history, historyIssue) = try await receiptHistory(using: client, status: status, append: append)
            try Task.checkCancellation()
            guard readID == id else { throw ClientError.stale }
            let combined = try validatedEntries(for: page, status: status, append: append)
            try publish(in: generation) {
                entries = isOpen ? combined : []
                mediaHistory = isOpen ? history.filter(allows) : []
                count = page.actionableCount
                next = isOpen ? page.next : nil
                issue = reset ? "The inbox changed. Showing the first page." : historyIssue
                loading = false
            }
        } catch is CancellationError {
            try checkReadCancellation(in: generation)
        } catch {
            try publishReadFailure(error, readID: id, in: generation)
        }
    }

    private func checkReadCancellation(in generation: ReconciliationGeneration?) throws {
        try Task.checkCancellation()
        if generation != nil { throw ClientError.stale }
    }

    private func readPage(
        using client: ChecklistClient, status: InboxStatus, cursor: String?
    ) async throws -> (OwnerInboxPage, reset: Bool) {
        do { return (try await .read(client, status: status, cursor: cursor, namespace: namespace), false) }
        catch ClientError.refused(_, "CURSOR_RESET") where cursor != nil {
            return (try await .read(client, status: status, namespace: namespace), true)
        }
    }

    private func receiptHistory(
        using client: ChecklistClient, status: InboxStatus, append: Bool
    ) async throws -> ([InboxEntry], String?) {
        guard status == .answered, isOpen, !append else { return (mediaHistory, nil) }
        do { return (try await MediaDecisionHistory.entries(using: client), nil) }
        catch is CancellationError { throw CancellationError() }
        catch { return ([], "Couldn’t load saved media receipts.") }
    }

    private func validatedEntries(for page: OwnerInboxPage, status: InboxStatus, append: Bool) throws -> [InboxEntry] {
        let combined = append ? entries + page.entries : page.entries
        guard (!append || count == page.actionableCount), combined.allSatisfy(allows),
              Set(combined.map(\.id)).count == combined.count,
              status != .open || (page.next == nil ? combined.count == page.actionableCount :
                                  combined.count < page.actionableCount) else { throw ClientError.invalidResponse }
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
            if !retry {
                entries = []
                mediaHistory = []
            }
            count = nil
            next = nil
            issue = failure.title
            loading = false
        }
        if retry { throw error }
    }

    private func publish(in generation: ReconciliationGeneration?, _ change: () -> Void) throws {
        if let generation { try generation.publish(change) }
        else { change() }
    }
}

public func ownerIssue(_ error: any Error) -> String {
    switch error {
    case ClientError.signingUnavailable: "Checklist could not sign with this Mac’s Secure Enclave key."
    case ClientError.ownerProofRefused(let reason): reason ?? "Owner proof refused"
    case ClientError.outcomeUnknown(let id): "Result pending · \(id)"
    case ClientError.invalidRequest: "Complete the selected action and check its requirements."
    case MediaInspectionIssue.heldVersionMissing: "Not checked. The server did not supply the held attachment version."
    case MediaInspectionIssue.inlineEvidenceMissing: "Not checked. The server did not supply the inline evidence for this target."
    case WatchIssue.changed, ClientError.refused(412, _): "The target changed. Refresh and inspect the current version."
    case ClientError.refused(_, let code): code.map { "Request refused · \($0)" } ?? "Request refused."
    default: WatchIssue(error).title
    }
}
