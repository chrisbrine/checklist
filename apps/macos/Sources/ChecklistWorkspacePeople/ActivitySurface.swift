import ChecklistSharedWeb
import Foundation

/// Shared Activity timeline surface conforming to `PageSurface`.
/// Enforces closed project scope and delivered-row ticket validation with zero file exposure.
@MainActor
package final class ActivitySurface: PeopleActionSurface {
    package let title = "Activity"
    package private(set) var projects: [PageProject]
    package let start = ["surface": "activity"]
    package let routes = PeopleReads.activityRoutes
    package let replyFields = PeopleReads.activityFields
    package let cursorNames = PeopleReads.activityCursors

    private weak var desk: (any ActivityDesk)?
    private var seenTickets = Set<ActivityTicketKey>()

    package init(projects: [PageProject], desk: any ActivityDesk) {
        self.desk = desk
        self.projects = projects
    }

    private var projectIDs: Set<PageID> { Set(projects.map { PageID($0.id) }) }

    package var capabilities: [String] {
        PeopleReads.surfaceCapabilities(for: requests)
    }

    package let requests: [String: PageRequestRule] = [
        "open_project": .init(["project_id"], press: true),
        "open_ticket": .init(["project_id", "task_id"], press: true),
    ]

    package func prepare() async { desk?.keep(projectIDs) }

    package func delivered(_ reply: PageValue, for address: PageAddress) throws {
        guard reply["schema_version"].number == 1 else { throw PageRefusal() }
        for row in reply["rows"].rows {
            guard let project = row["project_id"].id, projectIDs.contains(project) else { throw PageRefusal() }
            if let task = row["task_id"].id {
                seenTickets.insert(.init(project: project, task: task))
            }
        }
    }

    package func lists(_ file: PageFile) -> Bool { false }

    package func classes(of change: PageChange) -> [String] {
        PeopleReads.activityClasses(family: change.family, kind: change.kind)
    }

    package func scope(to projects: [PageProject]) {
        self.projects = projects
        let allowed = projectIDs
        seenTickets = seenTickets.filter { allowed.contains($0.project) }
        desk?.keep(allowed)
    }

    package func changed() { desk?.reread() }
    package func end() { seenTickets.removeAll() }

    func offerTitle(for kind: String) -> String {
        kind == "open_ticket" ? "Open ticket" : "Open project"
    }

    func submitOffer(_ label: String, action: @escaping @MainActor () -> Void) {
        desk?.offer(label, action: action)
    }

    func resolveAction(for request: PageRequest) throws -> @MainActor () -> Void {
        guard let desk else { throw PageRefusal() }
        let project = PageID(request.text("project_id"))
        if request.kind == "open_project" {
            return try PeopleReads.openProjectAction(project, allowed: projectIDs, open: desk.openProject)
        }
        guard request.kind == "open_ticket" else { throw PageRefusal() }
        let task = PageID(request.text("task_id"))
        guard seenTickets.contains(.init(project: project, task: task)) else { throw PageRefusal() }
        return { desk.openTicket(task, in: project) }
    }
}

private struct ActivityTicketKey: Hashable {
    let project: PageID
    let task: PageID
}
