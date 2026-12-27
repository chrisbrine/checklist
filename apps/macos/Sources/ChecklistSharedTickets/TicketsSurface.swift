import ChecklistSharedWeb
import ChecklistTicketIntents
import Foundation

/// Initial page start configuration supplied by the host.
package struct TicketsSurfaceStart: Equatable, Sendable {
    package let tab: String
    package let projectID: String?

    package init(tab: String = "tickets", projectID: String? = nil) {
        self.tab = tab
        self.projectID = projectID
    }
}

/// The Tickets, Epics and Triages shared surface.
/// Imports only Foundation, `ChecklistSharedWeb`, and `ChecklistTicketIntents` — never a client or command type.
@MainActor
package final class TicketsSurface: PageSurface {
    package let title: String
    package private(set) var projects: [PageProject]
    package let start: [String: String]
    package let routes = TicketsReads.routes
    package let replyFields = TicketsReads.fields
    package let cursorNames = TicketsReads.cursorNames
    package let reader: any PageReader
    private weak var sink: (any TicketIntentSink)?
    private weak var window: (any TicketWindow)?
    package private(set) var displayed = DisplayedTickets()
    private var selectionTurn = 0

    package init(
        _ reader: any PageReader,
        projects: [PageProject],
        start: TicketsSurfaceStart,
        sink: any TicketIntentSink,
        window: any TicketWindow
    ) {
        self.reader = reader
        self.projects = projects
        self.sink = sink
        self.window = window
        self.title = start.tab == "epics" ? "Epics" : "Tickets"
        var initial: [String: String] = ["tab": start.tab]
        if let projectID = start.projectID {
            initial["project"] = projectID
        } else {
            initial["surface"] = "all"
        }
        self.start = initial
    }

    package var capabilities: [String] {
        requests.keys.sorted() + ["place", "html_blocks", "verified_links", "native_strip", "native_panels"]
    }

    package let requests: [String: PageRequestRule] = [
        "ticket_selection": .init(["project_id", "revision"], optional: ["task_id", "triage_id"]),
        "deselect": .init([], optional: ["project_id"]),
        "ticket_change": .init(["project_id", "task_id", "revision", "what"], optional: ["anchor"]),
        "ticket_form": .init(["project_id", "task_id", "revision", "form"]),
        "new_ticket": .init(["project_id"], optional: ["epic_id"]),
        "note": .init(["project_id"], optional: ["task_id", "triage_id"]),
        "note_correct": .init(["project_id", "message_id"]),
        "files_add": .init(["project_id", "task_id"]),
        "file_manage": .init(["project_id", "task_id", "handle"]),
        "file_lookup": .init(["project_id", "task_id"]),
        "source_lookup": .init(["project_id", "task_id"]),
        "handles": .init(["project_id"], optional: ["task_id", "message_id"]),
        "hand_out": .init(["project_id", "handle"]),
        "row_menu": .init(["project_id", "task_id"], optional: ["anchor"]),
        "copy_text": .init(["project_id", "part"], optional: ["task_id", "message_id"]),
        "group_form": .init(["project_id", "group", "form"], optional: ["group_id", "revision"]),
        "bulk_form": .init(["project_id", "change"], optional: ["task_ids"], limits: ["task_ids": 131_072]),
        "work_form": .init(["project_id", "task_id", "revision", "form"]),
        "review_form": .init(["project_id", "task_id", "form"], optional: ["target_id", "request_id", "finding_id"]),
        "handoff_form": .init(["project_id", "task_id", "form"]),
        "open_request": .init(["project_id", "request_id"]),
        "open_project": .init(["project_id"]),
        "native_sheet": .init(["project_id", "sheet"]),
        "native_page": .init([], optional: ["project_id", "page"]),
        "view": .init([], optional: ["project_id", "query", "open"]),
        "saved_view": .init(["form"], optional: ["project_id", "id", "name"]),
    ]

    private var projectIDs: Set<PageID> { Set(projects.map { PageID($0.id) }) }

    package func accepts(_ address: PageAddress) -> Bool { TicketsReads.accepts(address) }

    package func delivered(_ reply: PageValue, for address: PageAddress) throws {
        try displayed.record(reply, for: address)
    }

    package func lists(_ file: PageFile) -> Bool { displayed.lists(file) }

    package func classes(of change: PageChange) -> [String] {
        TicketsReads.classes(change.family, kind: change.kind)
    }

    package func kept(of place: PageValue) -> String? {
        displayed.keptNote(of: place, in: projectIDs)
    }

    package func received(_ request: PageRequest) throws -> [String: String]? {
        if request.kind == "ticket_selection" || request.kind == "deselect" {
            selectionTurn = request.number
        }
        return nil
    }

    package func perform(_ request: PageRequest) async throws -> [String: String] {
        if request.kind == "handles" { return try readHandles(request) }
        if request.kind == "saved_view", request.text("form") == SavedViewAction.list.rawValue {
            return try listSavedViews(request)
        }
        guard let sink else { throw PageRefusal() }
        let intent = try TicketsIntentBuilder.build(request, shown: displayed, projects: projectIDs)
        try dispatchIntent(intent, request: request, sink: sink)
        return [:]
    }

    private func dispatchIntent(_ intent: TicketIntent, request: PageRequest, sink: any TicketIntentSink) throws {
        if isSelectionKind(request.kind), request.number < selectionTurn {
            throw PageRefusal()
        }
        if case let .view(query, opened) = intent {
            window?.remember(query, opened: opened)
        }
        if opensControl(intent), sink.isPresentingControl { throw PageRefusal() }
        guard sink.receive(intent) else { throw PageRefusal() }
    }

    private func isSelectionKind(_ kind: String) -> Bool {
        kind == "ticket_selection" || kind == "deselect"
    }

    package func scope(to projects: [PageProject]) {
        self.projects = projects
        displayed.keep(projectIDs)
        _ = sink?.receive(.deselect)
    }

    package func end() {
        displayed.keep([])
        _ = sink?.receive(.deselect)
    }

    private func opensControl(_ intent: TicketIntent) -> Bool {
        intent.formKind != nil || intent.kind == .rowMenu || intent.kind == .nativeSheet
    }

    private func readHandles(_ request: PageRequest) throws -> [String: String] {
        let project = PageID(request.text("project_id"))
        guard projectIDs.contains(project) else { throw PageRefusal() }
        let task = request.text("task_id"), message = request.text("message_id")
        let json = try displayed.handlesJSON(
            project: project,
            task: task.isEmpty ? nil : PageID(task),
            message: message.isEmpty ? nil : PageID(message)
        )
        return ["handles": json]
    }

    private func listSavedViews(_ request: PageRequest) throws -> [String: String] {
        let rawProject = request.text("project_id")
        if !rawProject.isEmpty, !projectIDs.contains(PageID(rawProject)) { throw PageRefusal() }
        let views = window?.savedViews(for: rawProject.isEmpty ? nil : TicketID(rawProject)) ?? []
        let rows: [[String: Any]] = views.map { ["id": $0.id.rawValue, "name": $0.name, "active": $0.isActive] }
        let data = try JSONSerialization.data(withJSONObject: rows, options: [.sortedKeys, .withoutEscapingSlashes])
        return ["views": String(decoding: data, as: UTF8.self)]
    }
}
