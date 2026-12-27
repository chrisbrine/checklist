import ChecklistOwner
import ChecklistTransport
import Foundation
import Observation

@MainActor @Observable
package final class WorkReviewState {
    package var credential: WorkCredential?
    package var originalClaim: WorkOriginalClaim?
    package var pending: WorkReviewTransactions.Pending?
    package var message: String?
    package var busy = false
    var timeline = WorkReviewTimeline()
    var sessions: [WorkReviewRecord] = []
    var historyError: String?
    var sessionError: String?
    package private(set) var unavailable = Set<String>()

    package init() {}
    private(set) var loadingHistory = false
    private var historyLoadID = UUID()

    package func restore(snapshot: WorkReviewSnapshot, transactions: WorkReviewTransactions) async {
        do {
            let saved = try await transactions.credential(on: snapshot)
            let original = try await transactions.originalClaim(on: snapshot)
            let operation = try await transactions.pending()
            try Task.checkCancellation()
            credential = saved
            originalClaim = original
            pending = operation
        } catch {
            if !Task.isCancelled { message = workIssue(error) }
        }
    }

    func loadSessions(using read: WorkReviewRead) async {
        do {
            let scoped = try await read.attachedSessions()
            try Task.checkCancellation()
            sessions = scoped
            sessionError = nil
        } catch {
            if !Task.isCancelled { sessionError = workIssue(error) }
        }
    }

    func history(using read: WorkReviewRead, more: Bool) async {
        guard !more || (!loadingHistory && timeline.next != nil) else { return }
        let loadID = UUID()
        historyLoadID = loadID
        loadingHistory = true
        defer { if historyLoadID == loadID { loadingHistory = false } }
        let cursor = more ? timeline.next : nil
        do {
            let page = try await read.history(cursor: cursor)
            try Task.checkCancellation()
            guard historyLoadID == loadID else { return }
            timeline.receive(page, more: more)
            historyError = nil
        } catch {
            if historyLoadID == loadID && !Task.isCancelled { historyError = workIssue(error) }
        }
    }

    package func run(_ command: WorkReviewCommand, using snapshot: WorkReviewSnapshot,
             transactions: WorkReviewTransactions, completed: () -> Void) async {
        guard !busy, pending == nil else { return }
        await act(command.method, completed: completed) { try await transactions.run(command, snapshot: snapshot) }
    }

    package func recover(using transactions: WorkReviewTransactions, completed: () -> Void) async {
        guard !busy, let pending else { return }
        await act(pending.method, completed: completed) { try await transactions.recover(pending) }
        if self.pending != nil && message != nil {
            do { self.pending = try await transactions.pending() }
            catch { message = workIssue(error) }
        }
    }

    private func act(_ method: String, completed: () -> Void,
                     perform: () async throws -> WorkReviewTransactions.Result) async {
        busy = true
        message = nil
        defer { busy = false }
        do {
            switch try await perform() {
            case .pending(let waiting): pending = waiting
            case .observed(let confirmation):
                pending = nil
                message = confirmation
            case .applied(let confirmation):
                pending = nil
                message = confirmation
                completed()
            }
        } catch is WorkRouteUnavailable {
            unavailable.insert(method)
        } catch let error as ClientError where error.isUnavailableProjection {
            unavailable.insert(method)
        } catch { message = workIssue(error) }
    }
}

package func workIssue(_ error: Error) -> String {
    if case ClientError.refused(_, "CHECKPOINT_REQUIRED") = error {
        return "Save a checkpoint under the pending review rules before acknowledging them."
    }
    if case ClientError.refused(_, let code) = error, let code {
        return code.workLabel
    }
    if case ClientError.invalidRequest = error { return "Complete the required fields." }
    return WatchIssue(error).title
}
