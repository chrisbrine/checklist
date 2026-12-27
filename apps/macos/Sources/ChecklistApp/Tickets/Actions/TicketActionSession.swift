import ChecklistOwner
import ChecklistTransport
import Foundation
import Observation

@MainActor @Observable
package final class TicketActionSession {
    package init() {}
    private var context = UUID()
    private var connected = false
    private var observing: WatchID?
    private var observedClient: ObjectIdentifier?
    private var action: Task<Void, Never>?

    package private(set) var pending: PendingTicketAction?
    package private(set) var preview: TicketArchivePreview?
    package private(set) var undo: TicketMutation?
    package private(set) var notice: String?
    package private(set) var issue: String?
    package var busy: Bool { action != nil }
    package var blocked: Bool { busy || pending != nil }

    package func observe(_ id: WatchID, client: ChecklistClient, connected: Bool) async {
        let newClient = ObjectIdentifier(client)
        if observing != id || observedClient != newClient {
            close()
            observing = id
            observedClient = newClient
            pending = nil
            undo = nil
            preview = nil
            notice = nil
            issue = nil
        }
        if !connected, self.connected { close() }
        self.connected = connected
        guard connected, !busy else { return }
        let observed = context
        do {
            let saved = try await makeChannel(client, id: id).pending()
            if observed == context, !Task.isCancelled, !busy { pending = saved }
        } catch {
            if observed == context, !Task.isCancelled { issue = TicketActionIssue.message(error) }
        }
    }

    package func close() {
        connected = false
        context = UUID()
        action?.cancel()
        action = nil
    }

    package func makeChannel(_ client: ChecklistClient, id: WatchID) -> TicketActionChannel {
        let observed = context
        let identity = ObjectIdentifier(client)
        return TicketActionChannel(client: client, screen: id, active: { [weak self] in
            await self?.accepts(observed, id: id, client: identity) == true
        })
    }

    private func accepts(_ observed: UUID, id: WatchID, client: ObjectIdentifier) -> Bool {
        connected && context == observed && observing == id && observedClient == client
    }

    package func run(_ command: TicketMutation, channel: TicketActionChannel, finished: @escaping () -> Void) {
        guard !blocked else { return }
        if command.method == .preview { preview = nil }
        perform(command, channel: channel, prior: nil, finished: finished)
    }

    package func retry(channel: TicketActionChannel, finished: @escaping () -> Void) {
        guard !busy, let pending else { return }
        perform(pending.command, channel: channel, prior: pending.id, finished: finished)
    }

    package func display(_ error: any Error) { issue = TicketActionIssue.message(error) }

    private func perform(
        _ command: TicketMutation, channel: TicketActionChannel, prior: String?, finished: @escaping () -> Void
    ) {
        guard connected else { return }
        let observed = context
        issue = nil
        notice = nil
        action = Task {
            defer { if context == observed { action = nil } }
            do {
                let result = try await channel.send(command, retryID: prior)
                guard context == observed else { return }
                try await settle(result, command: command, channel: channel, finished: finished)
            } catch {
                await recoverPending(error, channel: channel, observed: observed)
            }
        }
    }

    private func recoverPending(_ error: any Error, channel: TicketActionChannel, observed: UUID) async {
        guard context == observed else { return }
        display(error)
        do {
            let saved = try await channel.pending()
            if context == observed { pending = saved }
        } catch {
            if context == observed { display(error) }
        }
    }

    private func settle(
        _ result: OwnerResult, command: TicketMutation, channel: TicketActionChannel, finished: () -> Void
    ) async throws {
        switch result {
        case .pending(let id): pending = PendingTicketAction(id: id, command: command)
        case let .committed(id, value):
            let observed = context
            let effect = try await channel.finish(id, command: command, result: value)
            guard context == observed else { return }
            pending = nil
            switch effect {
            case .preview(let value): preview = value
            case let .changed(newUndo, text):
                undo = newUndo
                notice = text
                finished()
            }
        }
    }
}
