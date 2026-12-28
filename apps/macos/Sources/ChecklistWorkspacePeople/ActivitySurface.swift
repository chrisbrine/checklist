import ChecklistSharedWeb
import Foundation

/// Shared Activity timeline surface conforming to `PageSurface`.
/// Enforces closed route/field/cursor allowlists, strict DTO bounds, delivered-row ticket validation,
/// fresh host revalidation, and immediate revocation cleanup with zero file exposure.
@MainActor
package final class ActivitySurface: PeopleSurface {
    package let title = "Activity"
    package private(set) var projects: [PageProject]
    package let start: [String: String]
    package let routes = PeopleReads.activityRoutes
    package let replyFields = PeopleReads.activityFields
    package let cursorNames = PeopleReads.activityCursors

    private var desk: (any ActivityDesk)?
    // A passive head read can finish while an older page stays visible. Only
    // the page's display notification can promote either pending snapshot.
    private var pending: [Bool: ActivitySnapshot] = [:]
    private var reads: [Bool: UUID] = [:]
    private var shown: ActivitySnapshot?
    private(set) var scopeGeneration = 0
    private var ended = false

    package init(projects: [PageProject], desk: any ActivityDesk, selected: String? = nil) {
        self.projects = projects
        self.desk = desk
        var opening = ["surface": "activity"]
        if let selected, projects.contains(where: { PageID($0.id) == PageID(selected) }) {
            opening["activity_project"] = selected
        }
        start = opening
    }

    private var projectIDs: Set<PageID> { Set(projects.map { PageID($0.id) }) }
    private var activeIDs: Set<PageID> { Set(projects.filter { !$0.archived }.map { PageID($0.id) }) }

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
        reads[address.query["cursor"] == nil] = address.readID
        return true
    }

    package func delivered(_ reply: PageValue, for address: PageAddress) throws {
        let latest = address.query["cursor"] == nil
        guard !ended, reads[latest] == address.readID else { throw PageRefusal() }
        reads[latest] = nil
        let rows = try validatedHeader(reply, expectedProject: address.project)
        let allowed = address.project.map { Set([$0]) } ?? activeIDs
        var stagedTickets = Set<ScopedKey>()
        var seenEvents = Set<ScopedKey>()
        for row in rows {
            let (eventKey, ticket) = try parseRow(row, allowed: allowed)
            guard seenEvents.insert(eventKey).inserted else { throw PageRefusal() }
            if let ticket { stagedTickets.insert(ticket) }
        }
        pending[latest] = ActivitySnapshot(project: address.project, first: rows.first, tickets: stagedTickets)
    }

    package func lists(_ file: PageFile) -> Bool { false }

    package func classes(of change: PageChange) -> [String] {
        PeopleReads.activityClasses(family: change.family, kind: change.kind)
    }

    package func kept(of place: PageValue) -> String? {
        guard !ended else { return nil }
        let marker = place["activity"]
        if let latest = marker["latest"].flag {
            guard let snapshot = pending[latest], snapshot.matches(place, marker) else { return nil }
            shown = snapshot
            pending[latest] = nil
            if latest { pending[false] = nil }
        }
        return ActivityPlaceNote.kept(of: place, in: projectIDs)
    }

    package func scope(to projects: [PageProject]) {
        guard !ended else { return }
        let previous = activeIDs
        self.projects = projects
        scopeGeneration += 1
        let allowed = projectIDs
        reads.removeAll()
        let retained = previous.isSubset(of: activeIDs)
        pending = pending.filter { $0.value.covered(allowed, aggregateRetained: retained) }
        if shown?.covered(allowed, aggregateRetained: retained) == false { shown = nil }
        desk?.keep(allowed)
    }

    package func changed() {
        guard !ended else { return }
        desk?.reread()
    }

    package func end() {
        ended = true
        scopeGeneration += 1
        reads.removeAll()
        pending.removeAll()
        shown = nil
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

    private func parseRow(_ row: PageValue, allowed: Set<PageID>) throws -> (ScopedKey, ScopedKey?) {
        guard row.names.isSubset(of: PeopleReads.eventFields), row["data"].names.isSubset(of: ["reason"]),
              let id = row["id"].validID,
              let project = row["project_id"].id,
              allowed.contains(project),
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
            guard shown?.tickets.contains(.init(project: project, id: task)) == true else { throw PageRefusal() }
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
                  shown?.tickets.contains(.init(project: project, id: task)) == true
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

private struct ActivitySnapshot {
    let project: PageID?
    let firstProject: PageID
    let firstID: PageID
    let tickets: Set<ScopedKey>

    init(project: PageID?, first: PageValue?, tickets: Set<ScopedKey>) {
        self.project = project
        firstProject = first?["project_id"].id ?? PageID("")
        firstID = first?["id"].id ?? PageID("")
        self.tickets = tickets
    }

    func matches(_ place: PageValue, _ marker: PageValue) -> Bool {
        place["project"].id == (project ?? PageID("")) && marker["project"].id == firstProject
            && marker["id"].id == firstID && marker.names == ["latest", "project", "id"]
    }

    func covered(_ allowed: Set<PageID>, aggregateRetained: Bool) -> Bool {
        project.map(allowed.contains) ?? aggregateRetained
    }
}
