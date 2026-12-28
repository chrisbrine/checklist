import ChecklistSharedWeb
import Foundation

/// Shared Agents page surface conforming to `PageSurface`.
/// Enforces closed route/field/cursor allowlists, multi-project window scope,
/// delivered-row target resolution, fresh host revalidation, and `press: true` on external actions.
@MainActor
package final class AgentsSurface: PeopleSurface {
    package let title = "Agents"
    package private(set) var projects: [PageProject]
    package let start = ["surface": "agents"]
    package let routes = PeopleReads.agentsRoutes
    package let replyFields = PeopleReads.agentsFields
    package let cursorNames = PeopleReads.agentsCursors

    private var desk: (any PeopleDesk)?
    private var advertisedSheets = Set<PeopleSheetKind>()
    private var displayed = DisplayedPeople()
    private(set) var scopeGeneration = 0
    private var ended = false

    package init(projects: [PageProject], desk: any PeopleDesk) {
        self.projects = projects
        self.desk = desk
    }

    private var projectIDs: Set<PageID> { Set(projects.map { PageID($0.id) }) }

    package var capabilities: [String] {
        var list = requests.keys.filter { $0 != "native_sheet" }
        list.append(contentsOf: ["chrome", "native_page", "place"])
        if !advertisedSheets.isEmpty {
            list.append("native_sheet")
            list.append(contentsOf: advertisedSheets.map(\.rawValue))
        }
        return Array(Set(list)).sorted()
    }

    package let requests: [String: PageRequestRule] = [
        "received_shown": .init(["project_id", "session_id", "first_delivery_id", "next_cursor"], immediate: true),
        "open_project": .init(["project_id"], press: true),
        "open_ticket": .init(["project_id", "task_id"], press: true),
        "open_triage": .init(["project_id", "triage_id"], press: true),
        "open_work": .init(["project_id", "session_id"], press: true),
        "native_sheet": .init(
            ["sheet", "project_id"],
            optional: ["machine_id", "session_id", "task_id"],
            press: true
        ),
    ]

    package func prepare() async {
        guard !ended else { return }
        let generation = scopeGeneration
        desk?.keep(projectIDs)
        let allowed = await desk?.sheets() ?? []
        guard !ended, generation == scopeGeneration else { return }
        advertisedSheets = Set(allowed.compactMap(PeopleSheetKind.init(rawValue:)))
    }

    package func accepts(_ address: PageAddress) -> Bool {
        guard !ended else { return false }
        if let project = address.project, !projectIDs.contains(project) { return false }
        let previous = displayed.selected
        guard displayed.begin(address) else { return false }
        if previous != displayed.selected { scopeGeneration += 1 }
        return true
    }

    package func delivered(_ reply: PageValue, for address: PageAddress) throws {
        guard !ended else { throw PageRefusal() }
        try displayed.record(reply, for: address, projects: projectIDs)
    }

    package func lists(_ file: PageFile) -> Bool { false }

    package func received(_ request: PageRequest) throws -> [String: String]? {
        guard request.kind == "received_shown" else { return nil }
        try displayed.showReceived(request)
        return [:]
    }

    package func classes(of change: PageChange) -> [String] {
        PeopleReads.agentsClasses(family: change.family, kind: change.kind)
    }

    package func kept(of place: PageValue) -> String? {
        guard !ended else { return nil }
        return displayed.keptNote(of: place, in: projectIDs)
    }

    package func scope(to projects: [PageProject]) {
        guard !ended else { return }
        self.projects = projects
        scopeGeneration += 1
        let allowed = projectIDs
        displayed.keep(allowed)
        desk?.keep(allowed)
    }

    package func changed() {
        guard !ended else { return }
        desk?.reread()
    }

    package func end() {
        ended = true
        scopeGeneration += 1
        advertisedSheets.removeAll()
        displayed = DisplayedPeople()
        desk?.keep([])
        desk = nil
    }

    package func perform(_ request: PageRequest) async throws -> [String: String] {
        let resolved = try resolveAction(request)
        try await execute(resolved, request: request)
        return [:]
    }

    package func offer(_ request: PageRequest) {
        guard let resolved = try? resolveAction(request) else { return }
        let label = offerLabel(for: resolved)
        desk?.offer(label, action: offeredAction(request))
    }

    private func resolveAction(_ request: PageRequest) throws -> AgentsAction {
        guard !ended, desk != nil else { throw PageRefusal() }
        let project = try authorizedProject(request)
        switch request.kind {
        case "open_project":
            return .project(project)
        case "open_ticket", "open_triage", "open_work":
            return try resolveWorkDestination(request, project: project)
        case "native_sheet":
            return try resolveSheet(request, project: project)
        default:
            throw PageRefusal()
        }
    }

    private func resolveWorkDestination(_ request: PageRequest, project: PageID) throws -> AgentsAction {
        switch request.kind {
        case "open_ticket":
            let ticket = PageID(request.text("task_id"))
            guard displayed.hasTicket(ticket, in: project) else { throw PageRefusal() }
            return .ticket(project, ticket)
        case "open_triage":
            let triage = PageID(request.text("triage_id"))
            guard displayed.hasTriage(triage, in: project) else { throw PageRefusal() }
            return .triage(project, triage)
        default:
            let session = PageID(request.text("session_id"))
            guard displayed.hasWork(session, in: project) else { throw PageRefusal() }
            return .work(project, session)
        }
    }

    private func resolveSheet(_ request: PageRequest, project: PageID) throws -> AgentsAction {
        guard let kind = PeopleSheetKind(rawValue: request.text("sheet")),
              advertisedSheets.contains(kind)
        else { throw PageRefusal() }
        let fields = request.fields
        if kind == .sendNote {
            guard fields["machine_id"] == nil, let session = fields["session_id"],
                  fields["task_id"] != "" else { throw PageRefusal() }
            return .composer(try displayed.noteTarget(
                project: project, session: PageID(session), ticket: fields["task_id"].map(PageID.init)
            ))
        }
        guard let session = fields["session_id"], fields["task_id"] == nil,
              let action = PeopleComputerAction(rawValue: kind.rawValue),
              let machine = fields["machine_id"] else { throw PageRefusal() }
        return .computer(try displayed.computerTarget(action: action, project: project, machine: PageID(machine), session: PageID(session)))
    }

    /// Re-resolve after every suspension. Neither a grant change nor a changed row
    /// can substitute a different destination between validation and opening.
    private func execute(_ action: AgentsAction, request: PageRequest) async throws {
        guard let desk else { throw PageRefusal() }
        let generation = scopeGeneration
        try await action.revalidate(on: desk)
        try Task.checkCancellation()
        guard generation == scopeGeneration, try resolveAction(request) == action else { throw PageRefusal() }
        try action.open(on: desk)
    }

    private func offerLabel(for action: AgentsAction) -> String {
        switch action {
        case .project: "Open project"
        case .ticket: "Open ticket"
        case .triage: "Open Triage"
        case .work: "Show agent work"
        case .composer: "Send note"
        case .computer(let target): computerOfferLabel(target.action)
        }
    }

    private func computerOfferLabel(_ action: PeopleComputerAction) -> String {
        switch action {
        case .grant: "Give full access…"
        case .rename: "Rename computer…"
        case .revoke: "Revoke computer…"
        }
    }
}

private enum AgentsAction: Equatable {
    case project(PageID)
    case ticket(PageID, PageID)
    case triage(PageID, PageID)
    case work(PageID, PageID)
    case composer(PeopleNoteTarget)
    case computer(PeopleComputerTarget)

    @MainActor
    func revalidate(on desk: any PeopleDesk) async throws {
        switch self {
        case .project(let project): try await desk.revalidateProject(project)
        case .ticket(let project, let ticket): try await desk.revalidateTicket(ticket, in: project)
        case .triage(let project, let triage): try await desk.revalidateTriage(triage, in: project)
        case .work(let project, let session): try await desk.revalidateWork(session: session, in: project)
        case .composer(let target): try await desk.revalidateNote(target)
        case .computer(let target): try await desk.revalidateComputer(target)
        }
    }

    @MainActor
    func open(on desk: any PeopleDesk) throws {
        switch self {
        case .project(let project): desk.openProject(project)
        case .ticket(let project, let ticket): desk.openTicket(ticket, in: project)
        case .triage(let project, let triage): desk.openTriage(triage, in: project)
        case .work(let project, let session): desk.openWork(session: session, in: project)
        case .composer(let target): try desk.openComposer(target)
        case .computer(let target): try desk.openComputerControl(target)
        }
    }
}
