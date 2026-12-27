import ChecklistSharedWeb
import Foundation

/// Shared Activity timeline surface conforming to `PageSurface`.
/// Enforces closed route/field/cursor allowlists, strict DTO bounds, delivered-row ticket validation,
/// fresh host revalidation, and immediate revocation cleanup with zero file exposure.
@MainActor
package final class ActivitySurface: PeopleSurface {
    package let title = "Activity"
    package private(set) var projects: [PageProject]
    package let start = ["surface": "activity"]
    package let routes = PeopleReads.activityRoutes
    package let replyFields = PeopleReads.activityFields
    package let cursorNames = PeopleReads.activityCursors

    private var desk: (any ActivityDesk)?
    private var seenTickets = Set<ScopedKey>()
    private(set) var scopeGeneration = 0
    private var ended = false

    package init(projects: [PageProject], desk: any ActivityDesk) {
        self.projects = projects
        self.desk = desk
    }

    private var projectIDs: Set<PageID> { Set(projects.map { PageID($0.id) }) }

    package var capabilities: [String] {
        Set(requests.keys).union(["chrome", "native_page", "place"]).sorted()
    }

    package let requests: [String: PageRequestRule] = [
        "open_project": .init(["project_id"], press: true),
        "open_ticket": .init(["project_id", "task_id"], press: true),
    ]

    package func prepare() async {
        guard !ended else { return }
        desk?.keep(projectIDs)
    }

    package func accepts(_ address: PageAddress) -> Bool {
        guard !ended, address.path == ["workspace", "activity"] else { return false }
        if let project = address.project, !projectIDs.contains(project) { return false }
        if let text = address.query["text"], !PeopleReads.validSearchText(text) { return false }
        return true
    }

    package func delivered(_ reply: PageValue, for address: PageAddress) throws {
        guard !ended, address.path == ["workspace", "activity"] else { throw PageRefusal() }
        let rows = try validatedHeader(reply, expectedProject: address.project)
        var stagedTickets = Set<ScopedKey>()
        var seenEvents = Set<ScopedKey>()
        for row in rows {
            let (eventKey, ticket) = try parseRow(row, expectedProject: address.project)
            guard seenEvents.insert(eventKey).inserted else { throw PageRefusal() }
            if let ticket { stagedTickets.insert(ticket) }
        }
        seenTickets = stagedTickets
    }

    package func lists(_ file: PageFile) -> Bool { false }

    package func classes(of change: PageChange) -> [String] {
        PeopleReads.activityClasses(family: change.family, kind: change.kind)
    }

    package func kept(of place: PageValue) -> String? {
        guard !ended else { return nil }
        return ActivityPlaceNote.kept(of: place, in: projectIDs)
    }

    package func scope(to projects: [PageProject]) {
        guard !ended else { return }
        self.projects = projects
        scopeGeneration += 1
        let allowed = projectIDs
        seenTickets = seenTickets.filter { allowed.contains($0.project) }
        desk?.keep(allowed)
    }

    package func changed() {
        guard !ended else { return }
        desk?.reread()
    }

    package func end() {
        ended = true
        scopeGeneration += 1
        seenTickets.removeAll()
        desk?.keep([])
        desk = nil
    }

    package func perform(_ request: PageRequest) async throws -> [String: String] {
        let action = try resolveAction(request)
        try await execute(action)
        return [:]
    }

    package func offer(_ request: PageRequest) {
        guard let action = try? resolveAction(request) else { return }
        let label = offerLabel(for: action)
        desk?.offer(label, action: offeredAction(request))
    }

    private func validatedHeader(_ reply: PageValue, expectedProject: PageID?) throws -> [PageValue] {
        let rows = reply["rows"].rows
        guard reply.names.isSubset(of: PeopleReads.activityPageFields), reply.names.contains("rows"),
              reply["schema_version"].number == 1,
              reply["workspace_version"].number == 1,
              reply["surface"].text == "activity",
              reply["project_id"].id == expectedProject,
              let total = PeopleReads.decimalCount(reply["total"].text),
              total >= UInt64(rows.count),
              PeopleReads.validPagination(reply: reply, rowCount: rows.count)
        else { throw PageRefusal() }
        try validatePrevious(reply["previous_cursor"])
        return rows
    }

    private func validatePrevious(_ cursor: PageValue) throws {
        if PeopleReads.isAbsent(cursor) { return }
        guard let text = cursor.text, !text.isEmpty else { throw PageRefusal() }
    }

    private func parseRow(_ row: PageValue, expectedProject: PageID?) throws -> (ScopedKey, ScopedKey?) {
        guard row.names.isSubset(of: PeopleReads.eventFields), row["data"].names.isSubset(of: ["reason"]),
              let id = row["id"].validID,
              let project = row["project_id"].id,
              projectIDs.contains(project),
              expectedProject == nil || expectedProject == project,
              row["kind"].boundedText(PeopleReads.maxKindChars), row["created_at"].validID != nil
        else { throw PageRefusal() }
        try validateReason(row["data"]["reason"])
        let ticket = try parseOptionalTicket(row["task_id"], project: project)
        return (ScopedKey(project: project, id: id), ticket)
    }

    private func validateReason(_ reason: PageValue) throws {
        if PeopleReads.isAbsent(reason) { return }
        guard let text = reason.text, text.unicodeScalars.count <= PeopleReads.maxReasonChars else {
            throw PageRefusal()
        }
    }

    private func parseOptionalTicket(_ value: PageValue, project: PageID) throws -> ScopedKey? {
        if PeopleReads.isAbsent(value) { return nil }
        guard let taskID = value.validID else { throw PageRefusal() }
        return ScopedKey(project: project, id: taskID)
    }

    private func resolveAction(_ request: PageRequest) throws -> ActivityAction {
        guard !ended, desk != nil else { throw PageRefusal() }
        let project = try authorizedProject(request)
        switch request.kind {
        case "open_project":
            return .project(project)
        case "open_ticket":
            let task = PageID(request.text("task_id"))
            guard seenTickets.contains(.init(project: project, id: task)) else { throw PageRefusal() }
            return .ticket(project, task)
        default:
            throw PageRefusal()
        }
    }

    private func execute(_ action: ActivityAction) async throws {
        guard let desk else { throw PageRefusal() }
        let generation = scopeGeneration
        switch action {
        case .project(let project):
            try await desk.revalidateProject(project)
            try Task.checkCancellation()
            guard !ended, scopeGeneration == generation, projectIDs.contains(project) else { throw PageRefusal() }
            desk.openProject(project)
        case .ticket(let project, let task):
            try await desk.revalidateTicket(task, in: project)
            try Task.checkCancellation()
            guard !ended, scopeGeneration == generation, projectIDs.contains(project),
                  seenTickets.contains(.init(project: project, id: task))
            else { throw PageRefusal() }
            desk.openTicket(task, in: project)
        }
    }

    private func offerLabel(for action: ActivityAction) -> String {
        switch action {
        case .project: "Open project"
        case .ticket: "Open ticket"
        }
    }
}

private enum ActivityAction {
    case project(PageID)
    case ticket(PageID, PageID)
}
