import ChecklistSharedWeb
import Foundation

/// Shared Agents page surface conforming to `PageSurface`.
/// Enforces delivered-row target resolution, closed route allowlists, and `press: true` on external actions.
@MainActor
package final class AgentsSurface: PeopleActionSurface {
    package let title = "Agents"
    package private(set) var projects: [PageProject]
    package let start = ["surface": "agents"]
    package let routes = PeopleReads.agentsRoutes
    package let replyFields = PeopleReads.agentsFields
    package let cursorNames = PeopleReads.agentsCursors

    private weak var desk: (any PeopleDesk)?
    private var advertisedSheets = Set<String>()
    private var seenMachines = Set<ScopedPair>()
    private var seenSessions = Set<ScopedPair>()
    private var seenTickets = Set<ScopedPair>()
    private var seenTriages = Set<ScopedPair>()

    package init(projects: [PageProject], desk: any PeopleDesk) {
        self.projects = projects
        self.desk = desk
    }

    private var projectIDs: Set<PageID> { Set(projects.map { PageID($0.id) }) }

    package var capabilities: [String] {
        let available = PeopleReads.surfaceCapabilities(for: requests)
        return advertisedSheets.isEmpty ? available.filter { $0 != "native_sheet" } : available
    }

    package let requests: [String: PageRequestRule] = [
        "open_project": .init(["project_id"], press: true),
        "open_ticket": .init(["project_id", "task_id"], press: true),
        "open_triage": .init(["project_id", "triage_id"], press: true),
        "open_work": .init(["project_id", "session_id"], press: true),
        "native_sheet": .init(["sheet"], optional: ["project_id", "machine_id", "session_id"], press: true),
    ]

    package func prepare() async {
        desk?.keep(projectIDs)
        advertisedSheets = await desk?.sheets() ?? []
    }

    package func delivered(_ reply: PageValue, for address: PageAddress) throws {
        guard reply["schema_version"].number == 1 else { throw PageRefusal() }
        for row in reply["rows"].rows {
            try record(row: row, path: address.path)
        }
    }

    package func lists(_ file: PageFile) -> Bool { false }

    package func classes(of change: PageChange) -> [String] {
        PeopleReads.agentsClasses(family: change.family, kind: change.kind)
    }

    package func scope(to projects: [PageProject]) {
        self.projects = projects
        let allowed = projectIDs
        seenMachines = seenMachines.filter { allowed.contains($0.project) }
        seenSessions = seenSessions.filter { allowed.contains($0.project) }
        seenTickets = seenTickets.filter { allowed.contains($0.project) }
        seenTriages = seenTriages.filter { allowed.contains($0.project) }
        desk?.keep(allowed)
    }

    package func changed() { desk?.reread() }

    package func end() {
        seenMachines.removeAll()
        seenSessions.removeAll()
        seenTickets.removeAll()
        seenTriages.removeAll()
    }

    func submitOffer(_ label: String, action: @escaping @MainActor () -> Void) {
        desk?.offer(label, action: action)
    }

    private func record(row: PageValue, path: [String]) throws {
        guard let project = row["project_id"].id, projectIDs.contains(project) else { throw PageRefusal() }
        if path == ["agents", "roster"] {
            if let machine = row["id"].id { seenMachines.insert(.init(project: project, id: machine)) }
            for session in row["sessions"].rows { try recordSession(session, expectedProject: project) }
        } else if path == ["agents"] {
            try recordSession(row, expectedProject: project)
        } else if path.last == "received" {
            if let task = row["task_id"].id { seenTickets.insert(.init(project: project, id: task)) }
        }
    }

    private func recordSession(_ row: PageValue, expectedProject: PageID) throws {
        guard let project = row["project_id"].id, project == expectedProject, let id = row["id"].id else {
            throw PageRefusal()
        }
        seenSessions.insert(.init(project: project, id: id))
        if let machine = row["machine_id"].id { seenMachines.insert(.init(project: project, id: machine)) }
        for item in row["work"].rows + row["current_work"].rows {
            guard let itemID = item["id"].id else { continue }
            if item["kind"].text == "triage" {
                seenTriages.insert(.init(project: project, id: itemID))
            } else {
                seenTickets.insert(.init(project: project, id: itemID))
            }
        }
    }

    func resolveAction(for request: PageRequest) throws -> @MainActor () -> Void {
        guard let desk else { throw PageRefusal() }
        let project = PageID(request.text("project_id"))
        switch request.kind {
        case "open_project":
            return try PeopleReads.openProjectAction(project, allowed: projectIDs, open: desk.openProject)
        case "open_ticket", "open_triage", "open_work":
            return try targetAction(request, project: project, desk: desk)
        case "native_sheet":
            return try sheetAction(request, desk: desk)
        default:
            throw PageRefusal()
        }
    }

    private func targetAction(
        _ request: PageRequest,
        project: PageID,
        desk: any PeopleDesk
    ) throws -> @MainActor () -> Void {
        switch request.kind {
        case "open_ticket":
            let ticket = PageID(request.text("task_id"))
            guard seenTickets.contains(.init(project: project, id: ticket)) else { throw PageRefusal() }
            return { desk.openTicket(ticket, in: project) }
        case "open_triage":
            let triage = PageID(request.text("triage_id"))
            guard seenTriages.contains(.init(project: project, id: triage)) else { throw PageRefusal() }
            return { desk.openTriage(triage, in: project) }
        case "open_work":
            let session = PageID(request.text("session_id"))
            guard seenSessions.contains(.init(project: project, id: session)) else { throw PageRefusal() }
            return { desk.openWork(session: session, in: project) }
        default:
            throw PageRefusal()
        }
    }

    private func sheetAction(_ request: PageRequest, desk: any PeopleDesk) throws -> @MainActor () -> Void {
        let sheet = request.text("sheet")
        guard advertisedSheets.contains(sheet) else { throw PageRefusal() }
        let project = try optionalProject(from: request)
        let machine = try optionalScoped("machine_id", in: request, project: project, allowed: seenMachines)
        let session = try optionalScoped("session_id", in: request, project: project, allowed: seenSessions)
        return { desk.openSheet(sheet, project: project, machine: machine, session: session) }
    }

    private func optionalProject(from request: PageRequest) throws -> PageID? {
        let text = request.text("project_id")
        guard !text.isEmpty else { return nil }
        let project = PageID(text)
        guard projectIDs.contains(project) else { throw PageRefusal() }
        return project
    }

    private func optionalScoped(
        _ field: String,
        in request: PageRequest,
        project: PageID?,
        allowed: Set<ScopedPair>
    ) throws -> PageID? {
        let text = request.text(field)
        guard !text.isEmpty else { return nil }
        let id = PageID(text)
        if let project, !allowed.contains(.init(project: project, id: id)) { throw PageRefusal() }
        return id
    }

    func offerTitle(for kind: String) -> String {
        switch kind {
        case "open_ticket": "Open ticket"
        case "open_triage": "Open Triage"
        case "open_work": "Show agent work"
        case "native_sheet": "Open action"
        default: "Open project"
        }
    }
}

private struct ScopedPair: Hashable {
    let project: PageID
    let id: PageID
}
