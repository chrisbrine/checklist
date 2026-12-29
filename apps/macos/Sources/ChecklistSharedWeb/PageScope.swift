import ChecklistTransport
import Foundation

/// The projects that one view may read now. The window gives them. An ended grant takes one away at once, also
/// from a read that is under way.
final class PageScope: @unchecked Sendable {
    static let limit = 2_048
    private let lock = NSLock()
    private var rows: [PageProject] = []
    private var known: [OpaqueID: PageProject] = [:]
    private var ended = Set<OpaqueID>()
    private var changes = 0

    init(_ projects: [PageProject]) { replace(with: projects) }

    var projects: [PageProject] { lock.withLock { rows } }
    var ids: Set<OpaqueID> { lock.withLock { Set(known.keys) } }
    /// Rises with every change. A cursor and a running read belong to one value.
    var epoch: Int { lock.withLock { changes } }

    func project(_ id: String?) -> PageProject? { lock.withLock { id.flatMap { known[$0.opaqueID] } } }

    /// A request that names a project can only be about one of these.
    func allows(_ request: PageRequest) -> Bool { request.fields["project_id"].map { project($0) != nil } ?? true }

    /// A list from before the end of a grant cannot bring its project back. A list without it ends that.
    /// More projects than the limit leave none, so a page never shows a part as if it were all.
    @discardableResult
    func replace(with projects: [PageProject]) -> Bool {
        lock.withLock {
            guard projects != rows || !ended.isEmpty else { return false }
            ended.formIntersection(projects.map(\.id.opaqueID))
            let next = projects.filter { !ended.contains($0.id.opaqueID) }
            guard next != rows else { return false }
            install(next.count <= Self.limit && next.allSatisfy { NativeProjection.identifierValid($0.id) } ? next : [])
            return true
        }
    }

    /// Too many of these to show, without those whose access ended.
    func overflows(_ projects: [PageProject]) -> Bool {
        lock.withLock { projects.count { !ended.contains($0.id.opaqueID) } > Self.limit }
    }

    func end(_ id: String) -> Bool {
        lock.withLock {
            guard known[id.opaqueID] != nil else { return false }
            ended.insert(id.opaqueID)
            install(rows.filter { $0.id.opaqueID != id.opaqueID })
            return true
        }
    }

    func close() { lock.withLock { install([]) } }

    private func install(_ projects: [PageProject]) {
        rows = projects
        known = Dictionary(projects.map { ($0.id.opaqueID, $0) }) { first, _ in first }
        changes += 1
    }

    func bootstrap(sequence: Int?) throws -> Wire {
        let list: [Wire] = projects.map {
            ["id": $0.id, "selector": $0.selector, "name": $0.name,
             "archived": $0.archived, "tickets_readable": true, "revision": "1"]
        }
        var body: Wire = ["data": ["projects": list]]
        if let sequence {
            body["events_covered"] = true
            body["event_cursor"] = "view_\(sequence)"
        }
        return ["status": 200, "body": String(decoding: try JSONSerialization.data(withJSONObject: body), as: UTF8.self)]
    }
}
