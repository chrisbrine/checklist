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
    private let scope: PageScope
    private let observesAllProjects: Bool
    private(set) var sequence = 0
    private(set) var subscribed = false
    private var history: [Wire] = []
    /// The position at which this view lost a project, until the page says that it forgot everything from before.
    private var lostAt: Int?
    var owesForgetting: Bool { lostAt != nil }
    var send: (Wire) -> Void = { _ in }
    /// Access to one project ended, or to all of them.
    var revoke: (String?) -> Void = { _ in }
    private let classes: (PageChange) -> [String]

    init(scope: PageScope, observesAllProjects: Bool = false, classes: @escaping (PageChange) -> [String]) {
        (self.scope, self.observesAllProjects, self.classes) = (scope, observesAllProjects, classes)
    }

    /// False when the page has to read everything again first.
    @discardableResult
    func subscribe(after cursor: String) throws -> Bool {
        guard !subscribed else { throw WatchIssue.denied }
        let position = try position(of: cursor)
        subscribed = true
        guard position >= sequence - history.count else { send(resetFrame); return false }
        history.suffix(sequence - position).forEach(send)
        return true
    }

    /// The page holds nothing any more from before this position.
    func forget(before cursor: String) throws {
        if try position(of: cursor) >= lostAt ?? 0 { lostAt = nil }
    }

    private func position(of cursor: String) throws -> Int {
        guard cursor.hasPrefix("view_"), let position = Int(cursor.dropFirst(5)), (0...sequence).contains(position) else { throw WatchIssue.denied }
        return position
    }

    func unsubscribe() { subscribed = false }

    func heartbeat() {
        if subscribed { send(["type": "heartbeat", "sequence": sequence]) }
    }

    private var resetFrame: Wire { ["type": "reset", "sequence": sequence] }

    /// Everything that the page holds may be old, or belongs to a project that this view lost.
    func restart(lost: Bool = false) {
        sequence += 1
        if lost { lostAt = sequence }
        history = []
        if subscribed { send(resetFrame) }
    }

    func receive(_ changes: [ResourceInvalidation], reset: Bool) {
        let local = changes.filter { $0.projectID == nil || scope.project($0.projectID) != nil }
        let ended = local.filter { ["grant_revoked", "scope_revoked"].contains($0.kind) }
        if !ended.isEmpty {
            // One of them restarts the page, so the other changes are read again with it.
            if ended.contains(where: { $0.projectID == nil }) { return revoke(nil) }
            return ended.forEach { revoke($0.projectID) }
        }
        if reset || local.contains(where: { $0.projectID == nil }) { return restart() }
        if observesAllProjects && hasForeignObservedChange(changes) { return restart() }
        for change in local {
            guard let project = change.projectID else { continue }
            let classes = classes(PageChange(kind: change.kind, family: change.entityKind, project: PageID(project)))
            if !classes.isEmpty { publish(change.entityKind ?? change.kind, id: change.entityID ?? "*", in: project, classes) }
        }
    }

    private func hasForeignObservedChange(_ changes: [ResourceInvalidation]) -> Bool {
        changes.contains { change in
            guard let project = change.projectID, scope.project(project) == nil else { return false }
            return !classes(PageChange(kind: change.kind, family: change.entityKind, project: PageID(project))).isEmpty
        }
    }

    func publish(_ kind: String, id: String, in project: String, _ classes: [String]) {
        sequence += 1
        let event: Wire = ["type": "change", "project": project, "kind": kind, "id": id, "classes": classes, "sequence": sequence]
        history.append(event)
        if history.count > 128 { history.removeFirst() }
        if subscribed { send(event) }
    }
}
