import ChecklistTransport
import Foundation

/// The connection calls this only from a successful reconciliation publication.
/// No subscription owns a client watch, a service cursor, or the right to advance it.
@MainActor
package final class DesktopEvents {
    private var pages: [UUID: (ChecklistClient, DesktopStream)] = [:]
    package init() {}

    func add(_ stream: DesktopStream, client: ChecklistClient) -> UUID {
        let key = UUID()
        pages[key] = (client, stream)
        return key
    }

    func remove(_ key: UUID) { pages[key] = nil }

    package func publish(_ changes: [ResourceInvalidation], reset: Bool, client: ChecklistClient) {
        for (owner, page) in pages.values where owner === client {
            page.receive(changes, reset: reset)
        }
    }
}

@MainActor
final class DesktopStream {
    static let interval = 12
    let project: String
    private(set) var sequence = 0
    private(set) var subscribed = false
    private var history: [Wire] = []
    var send: (Wire) -> Void = { _ in }
    var revoke: () -> Void = {}

    init(project: String) { self.project = project }

    func subscribe(after cursor: String) throws {
        guard !subscribed, cursor.hasPrefix("view_"), let position = Int(cursor.dropFirst(5)),
              (0...sequence).contains(position) else { throw WatchIssue.denied }
        subscribed = true
        if position < sequence - history.count { send(resetFrame) }
        else { history.suffix(sequence - position).forEach(send) }
    }

    func unsubscribe() { subscribed = false }

    func heartbeat() {
        if subscribed { send(["type": "heartbeat", "sequence": sequence]) }
    }

    private var resetFrame: Wire { ["type": "reset", "sequence": sequence] }

    func receive(_ changes: [ResourceInvalidation], reset: Bool) {
        let local = changes.filter { $0.projectID == nil || $0.projectID.opaqueID == project.opaqueID }
        if local.contains(where: { ["grant_revoked", "scope_revoked"].contains($0.kind) }) {
            revoke()
            return
        }
        if reset || local.contains(where: { $0.projectID == nil }) {
            sequence += 1
            history = []
            if subscribed { send(resetFrame) }
            return
        }
        for change in local where ProjectionInvalidationRules.changesMedia(change.entityKind, kind: change.kind) {
            sequence += 1
            let event: Wire = ["type": "change", "project": project, "kind": change.entityKind ?? change.kind,
                               "id": change.entityID ?? "*", "sequence": sequence]
            history.append(event)
            if history.count > 128 { history.removeFirst() }
            if subscribed { send(event) }
        }
    }
}
