import ChecklistSharedWeb
import Foundation

/// The Needs You page of all projects that the window shows. It names rows and edits a draft. The strip of the app answers.
@MainActor
package final class NeedsYouSurface: PageSurface {
    package let title = "Needs You"
    package private(set) var projects: [PageProject]
    package let start = ["surface": "inbox"]
    package let routes = NeedsYouReads.routes
    package let replyFields = NeedsYouReads.fields
    package let unusedFields = NeedsYouReads.unused
    package let cursorNames = ["next_cursor": "cursor"]
    private weak var desk: (any NeedsYouDesk)?
    private var sheets = Set<String>()
    private var shown = NeedsYouShown()
    private var selected: NeedsYouRequest?
    /// The app still reads this one.
    private var opening: NeedsYouRequest?
    /// The newest selection. An older one that the app is still reading cannot take its place.
    private var turn = 0

    package init(projects: [PageProject], desk: any NeedsYouDesk) { (self.projects, self.desk) = (projects, desk) }

    package func prepare() async {
        desk?.keep(ids)
        sheets = await desk?.sheets() ?? []
    }

    private var ids: Set<PageID> { Set(projects.map { PageID($0.id) }) }

    package var capabilities: [String] { requests.keys.sorted() + sheets.sorted() }

    package let requests: [String: PageRequestRule] = {
        let file = ["presentation", "field_id", "files_seen"], look = ["presentation", "list", "file"]
        return [
            "request_selection": .init(["project_id", "request_id", "revision", "form_revision"]),
            "deselect": .init(),
            "draft_edit": .init(["presentation", "field_id", "seen", "value"], limits: ["value": 65_536], immediate: true),
            "choose_file": .init(file, optional: ["file"], press: true), "remove_file": .init(file + ["file"], press: true),
            "check_file": .init(file + ["file"], press: true), "relink_file": .init(file + ["file"], press: true),
            "look": .init(look, press: true), "compare": .init(look, press: true),
            "open_ticket": .init(["project_id", "task_id"], press: true), "open_project": .init(["project_id"], press: true),
            "native_sheet": .init(["sheet"], press: true),
        ]
    }()

    package func delivered(_ reply: PageValue, for address: PageAddress) throws { try shown.record(reply, for: address) }
    package func lists(_ file: PageFile) -> Bool { shown.lists(file) }
    package func classes(of change: PageChange) -> [String] { NeedsYouReads.classes(change.family, kind: change.kind) }

    package func kept(of place: PageValue) -> String? { shown.note(of: place, in: ids) }

    package func scope(to projects: [PageProject]) {
        self.projects = projects
        shown.keep(ids)
        desk?.keep(ids)
        if let selected, !ids.contains(selected.project) { self.selected = nil }
        guard let opening, !ids.contains(opening.project) else { return }
        self.opening = nil
        turn += 1
    }

    package func changed() { desk?.reread() }
    package func end() { release() }

    private func release() {
        turn += 1
        (selected, opening) = (nil, nil)
        desk?.deselect()
    }

    package func received(_ request: PageRequest) throws -> [String: String]? {
        switch request.kind {
        case "draft_edit": return try edit(request)
        case "request_selection", "deselect": turn = request.number
        default: break
        }
        return nil
    }

    package func perform(_ request: PageRequest) async throws -> [String: String] {
        switch request.kind {
        case "request_selection": return try await select(request)
        case "deselect": if turn == request.number { release() }
        default: try action(request)()
        }
        return [:]
    }

    package func offer(_ request: PageRequest) {
        guard (try? action(request)) != nil else { return }
        let titles = ["choose_file": "Choose file…", "remove_file": "Remove the file", "check_file": "Check the upload again",
                      "relink_file": "Find the file again…", "look": "Look at the file", "compare": "Compare the files",
                      "open_ticket": "Open the ticket", "open_project": "Open the project", "native_sheet": "Open the list"]
        // The press can come much later, so everything is checked again then.
        desk?.offer(titles[request.kind] ?? "Go on") { [weak self] in try? self?.action(request)() }
    }

    private func select(_ request: PageRequest) async throws -> [String: String] {
        let wanted = NeedsYouRequest(project: PageID(request.text("project_id")), id: PageID(request.text("request_id")))
        let versions = NeedsYouVersions(revision: request.text("revision"), form: request.text("form_revision"))
        guard let desk, shown.versions(of: wanted) == versions else { throw PageRefusal() }
        opening = wanted
        defer { if turn == request.number { opening = nil } }
        try await desk.select(wanted, at: versions)
        guard turn == request.number, ids.contains(wanted.project), let presentation = desk.presentation else { throw PageRefusal() }
        selected = wanted
        return ["presentation": presentation, "draft": desk.draft]
    }

    /// The request that the strip shows now. A late request about the one before reaches nothing.
    private func current(_ request: PageRequest) throws -> (NeedsYouRequest, any NeedsYouDesk) {
        guard let selected, let desk, let presentation = desk.presentation, presentation == request.text("presentation") else { throw PageRefusal() }
        return (selected, desk)
    }

    private func number(_ text: String) throws -> Int {
        guard let value = Int(text), value >= 0, String(value) == text else { throw PageRefusal() }
        return value
    }

    private func edit(_ request: PageRequest) throws -> [String: String] {
        let (selected, desk) = try current(request), field = request.text("field_id")
        guard let isChoice = shown.isChoice(field, of: selected) else { throw PageRefusal() }
        let change = isChoice ? try choice(request.text("value")) : .text(request.text("value"))
        guard let receipt = try desk.edit(field, change, from: source(request), seen: number(request.text("seen"))) else { throw PageRefusal() }
        var reply = ["version": String(receipt.version), "state": receipt.state]
        reply["reason"] = receipt.reason
        return reply
    }

    private func source(_ request: PageRequest) -> NeedsYouSource { .init(view: request.view, sequence: request.number) }

    /// The part that changed: `{"option_ids": […]}` or `{"custom_text": "…"}`.
    private func choice(_ text: String) throws -> NeedsYouChange {
        guard let parts = try JSONSerialization.jsonObject(with: Data(text.utf8)) as? [String: Any], parts.count == 1 else { throw PageRefusal() }
        if let ids = parts["option_ids"] as? [String] { return .options(ids) }
        guard let own = parts["custom_text"] as? String else { throw PageRefusal() }
        return .text(own)
    }

    /// Checks everything now, and gives back what one press may do.
    private func action(_ request: PageRequest) throws -> @MainActor () throws -> Void {
        switch request.kind {
        case "choose_file", "remove_file", "check_file", "relink_file": return try fileAction(request)
        case "look", "compare": return try lookAction(request)
        default: return try move(request)
        }
    }

    private func fileAction(_ request: PageRequest) throws -> @MainActor () throws -> Void {
        let (_, desk) = try current(request), seen = try number(request.text("files_seen"))
        let place = request.text("file").isEmpty ? nil : try number(request.text("file"))
        let action: NeedsYouFileAction
        switch (request.kind, place) {
        case ("choose_file", _): action = .choose(place)
        case ("remove_file", let place?): action = .remove(place)
        case ("check_file", let place?): action = .check(place)
        case ("relink_file", let place?): action = .relink(place)
        default: throw PageRefusal()
        }
        return { [source = source(request)] in try desk.file(action, field: request.text("field_id"), from: source, seen: seen) }
    }

    private func lookAction(_ request: PageRequest) throws -> @MainActor () throws -> Void {
        let (selected, desk) = try current(request)
        guard let file = try shown.file(request.text("list"), number(request.text("file")), of: selected) else { throw PageRefusal() }
        guard request.kind == "compare" else { return { try desk.look(at: [file]) } }
        guard let now = shown.file("target", 0, of: selected), now != file else { throw PageRefusal() }
        return { try desk.look(at: [now, file]) }
    }

    private func move(_ request: PageRequest) throws -> @MainActor () throws -> Void {
        guard let desk else { throw PageRefusal() }
        let project = PageID(request.text("project_id")), ticket = PageID(request.text("task_id"))
        switch request.kind {
        case "native_sheet":
            guard sheets.contains(request.text("sheet")) else { throw PageRefusal() }
            return { desk.openSheet(request.text("sheet")) }
        case "open_ticket":
            guard shown.hasTicket(ticket, in: project) else { throw PageRefusal() }
            return { desk.openTicket(ticket, in: project) }
        default:
            guard projects.contains(where: { PageID($0.id) == project }) else { throw PageRefusal() }
            return { desk.openProject(project) }
        }
    }
}
