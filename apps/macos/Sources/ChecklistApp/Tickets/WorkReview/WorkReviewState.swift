import ChecklistOwner
import ChecklistTransport
import Foundation
import Observation

@MainActor @Observable
final class WorkReviewState {
    var credential: WorkCredential?
    var pending: WorkReviewTransactions.Pending?
    var message: String?
    var busy = false
    var timeline = WorkReviewTimeline()
    var sessions: [WorkReviewRecord] = []
    var historyError: String?
    var sessionError: String?
    private(set) var loadingHistory = false
    private var historyLoadID = UUID()

    func restore(snapshot: WorkReviewSnapshot, transactions: WorkReviewTransactions) async {
        do {
            let saved = try await transactions.credential(on: snapshot)
            let operation = try await transactions.pending()
            try Task.checkCancellation()
            credential = saved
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

    func run(_ command: WorkReviewCommand, using snapshot: WorkReviewSnapshot,
             transactions: WorkReviewTransactions, completed: () -> Void) async {
        guard !busy, pending == nil else { return }
        await act(completed: completed) { try await transactions.run(command, snapshot: snapshot) }
    }

    func recover(using transactions: WorkReviewTransactions, completed: () -> Void) async {
        guard !busy, let pending else { return }
        await act(completed: completed) { try await transactions.recover(pending) }
        if self.pending != nil && message != nil {
            do { self.pending = try await transactions.pending() }
            catch { message = workIssue(error) }
        }
    }

    private func act(completed: () -> Void, perform: () async throws -> WorkReviewTransactions.Result) async {
        busy = true
        message = nil
        defer { busy = false }
        do {
            switch try await perform() {
            case .pending(let waiting): pending = waiting
            case .applied(let confirmation):
                pending = nil
                message = confirmation
                completed()
            }
        } catch { message = workIssue(error) }
    }
}

func workIssue(_ error: Error) -> String {
    if case ClientError.refused(_, let code) = error, let code {
        return code.workLabel
    }
    if case ClientError.invalidRequest = error { return "Complete the required fields." }
    return WatchIssue(error).title
}
