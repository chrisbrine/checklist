import ChecklistSharedWeb
import Foundation

/// Shared Overview surface conforming to `PageSurface`.
/// Tracks delivered tickets, requests, and completed-digest completion before permitting `clear_digest`.
@MainActor
package final class OverviewSurface: PageSurface {
    package let title = "Overview"
    package private(set) var projects: [PageProject]
    package let start = ["surface": "overview"]
    package let routes = SummaryReads.overviewRoutes
    package let replyFields = SummaryReads.overviewFields
    package let cursorNames = SummaryReads.overviewCursors

    private weak var desk: (any OverviewDesk)?
    private var seenTickets = Set<OverviewItemKey>()
    private var seenRequests = Set<OverviewRequestKey>()
    private var completedDigestReady = false

    package init(projects: [PageProject], desk: any OverviewDesk) {
        self.desk = desk
        self.projects = projects
    }

    private var projectIDs: Set<PageID> { Set(projects.map { PageID($0.id) }) }

    package var capabilities: [String] {
        SummaryReads.surfaceCapabilities(for: requests)
    }

    package let requests: [String: PageRequestRule] = [
        "open_project": .init(["project_id"], press: true),
        "open_ticket": .init(["project_id", "task_id"], press: true),
        "open_inbox": .init([], optional: ["project_id", "kind", "id", "query"], press: true),
        "clear_digest": .init([], optional: ["project_id"], press: true),
    ]

    package func prepare() async { desk?.keep(projectIDs) }

    package func accepts(_ address: PageAddress) -> Bool {
        SummaryReads.acceptsOverview(address)
    }

    package func delivered(_ reply: PageValue, for address: PageAddress) throws {
        if address.path == ["workspace", "overview"] {
            try recordOverview(reply, surface: address.query["surface"] ?? "")
        } else if address.path == ["workspace", "overview", "summary"] {
            try recordSummary(reply)
        } else {
            try recordRequestPreview(reply)
        }
    }

    package func lists(_ file: PageFile) -> Bool { false }

    package func classes(of change: PageChange) -> [String] {
        SummaryReads.overviewClasses(family: change.family, kind: change.kind)
    }

    package func scope(to projects: [PageProject]) {
        self.projects = projects
        completedDigestReady = false
        pruneDelivered(keeping: projectIDs)
    }

    private func pruneDelivered(keeping allowed: Set<PageID>) {
        seenTickets = seenTickets.filter { allowed.contains($0.project) }
        seenRequests = seenRequests.filter { allowed.contains($0.project) }
        desk?.keep(allowed)
    }

    package func changed() { desk?.reread() }

    package func end() {
        seenTickets.removeAll()
        seenRequests.removeAll()
        completedDigestReady = false
    }

    package func perform(_ request: PageRequest) async throws -> [String: String] {
        if request.kind == "clear_digest" {
            return try await performClearDigest(request)
        }
        try action(for: request)()
        return [:]
    }

    package func offer(_ request: PageRequest) {
        guard request.kind != "clear_digest", (try? action(for: request)) != nil else { return }
        let label = request.kind == "open_ticket" ? "Open ticket" : request.kind == "open_inbox" ? "Open Needs You" : "Open project"
        desk?.offer(label) { [weak self] in try? self?.action(for: request)() }
    }

    private func recordOverview(_ reply: PageValue, surface: String) throws {
        if surface == "overview" {
            let groups = reply["groups"]
            for name in SummaryReads.overviewSurfaces where name != "overview" {
                try recordGroup(groups[name], name: name)
            }
        } else {
            try recordGroup(reply, name: surface)
        }
    }

    private func recordGroup(_ group: PageValue, name: String) throws {
        guard !group.names.isEmpty else { return }
        if group["available"].flag == false { return }
        for row in group["rows"].rows {
            guard let project = row["project_id"].id, projectIDs.contains(project) else { throw PageRefusal() }
            if name != "project_counts", let id = row["id"].id {
                seenTickets.insert(.init(project: project, id: id))
            }
        }
        if name == "completed_since" {
            completedDigestReady = group["has_more"].flag == false && !group["rows"].rows.isEmpty
        }
    }

    private func recordSummary(_ reply: PageValue) throws {
        let tickets = reply["tickets"]
        if tickets["available"].flag != false {
            for row in tickets["rows"].rows {
                guard let project = row["project_id"].id, projectIDs.contains(project), let id = row["id"].id else {
                    throw PageRefusal()
                }
                seenTickets.insert(.init(project: project, id: id))
            }
        }
        let requests = reply["requests"]
        if requests["available"].flag != false {
            for row in requests["rows"].rows {
                guard let project = row["project_id"].id, projectIDs.contains(project),
                      let id = row["id"].id, let kind = row["kind"].text else { throw PageRefusal() }
                seenRequests.insert(.init(project: project, kind: kind, id: id))
            }
        }
    }

    private func recordRequestPreview(_ reply: PageValue) throws {
        let summary = reply["item"]["summary"]
        guard let project = summary["project_id"].id, projectIDs.contains(project),
              let id = summary["id"].id, let kind = summary["kind"].text else { throw PageRefusal() }
        seenRequests.insert(.init(project: project, kind: kind, id: id))
    }

    private func performClearDigest(_ request: PageRequest) async throws -> [String: String] {
        guard let desk, completedDigestReady else { throw PageRefusal() }
        let projectText = request.text("project_id")
        let project = projectText.isEmpty ? nil : PageID(projectText)
        if let project, !projectIDs.contains(project) { throw PageRefusal() }
        let since = try await desk.clearDigest(project: project)
        completedDigestReady = false
        return ["since": since]
    }

    private func action(for request: PageRequest) throws -> @MainActor () -> Void {
        guard let desk else { throw PageRefusal() }
        switch request.kind {
        case "open_project":
            let project = PageID(request.text("project_id"))
            guard projectIDs.contains(project) else { throw PageRefusal() }
            return { desk.openProject(project) }
        case "open_ticket":
            let project = PageID(request.text("project_id")), task = PageID(request.text("task_id"))
            guard seenTickets.contains(.init(project: project, id: task)) else { throw PageRefusal() }
            return { desk.openTicket(task, in: project) }
        case "open_inbox":
            return try inboxAction(request, desk: desk)
        default:
            throw PageRefusal()
        }
    }

    private func inboxAction(_ request: PageRequest, desk: any OverviewDesk) throws -> @MainActor () -> Void {
        let projectText = request.text("project_id"), idText = request.text("id"), kindText = request.text("kind")
        let project = projectText.isEmpty ? nil : PageID(projectText)
        if let project, !projectIDs.contains(project) { throw PageRefusal() }
        if !idText.isEmpty {
            guard let project, !kindText.isEmpty,
                  seenRequests.contains(.init(project: project, kind: kindText, id: PageID(idText)))
            else { throw PageRefusal() }
            return { desk.openInbox(project: project, kind: kindText, id: PageID(idText)) }
        }
        return { desk.openInbox(project: project, kind: nil, id: nil) }
    }
}

private struct OverviewItemKey: Hashable {
    let project: PageID
    let id: PageID
}

private struct OverviewRequestKey: Hashable {
    let project: PageID
    let kind: String
    let id: PageID
}
