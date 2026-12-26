import ChecklistSharedWeb
import Foundation

/// A page of a module that sees only the shared web module: a list of requests in several projects, whose rows
/// have a second list inside.
@MainActor
package final class BoardSurface: PageSurface {
    package let title = "Board"
    package private(set) var projects: [PageProject]
    package let reader: any PageReader
    package private(set) var shown: [PageValue] = []
    package private(set) var asked: [PageRequest] = []
    package private(set) var offered: [String] = []
    package private(set) var ended = false
    /// The surface works for a request of one project until this returns.
    package var reading: @MainActor () async -> Void = {}

    package init(_ reader: any PageReader, projects: [PageProject]) { (self.reader, self.projects) = (reader, projects) }

    package static func register(in pages: PageRegistry, projects: [PageProject], made: @escaping (BoardSurface) -> Void) {
        pages.register("board") { reader in
            let surface = BoardSurface(reader, projects: projects)
            made(surface)
            return surface
        }
    }

    package let start = ["surface": "inbox"]
    /// Known only after `prepare`, as with a list that the app has to look up first.
    package private(set) var capabilities: [String] = []
    package func prepare() async {
        await Task.yield()
        capabilities = ["typed"]
    }
    package let cursorNames = ["next_cursor": "cursor", "more_members": "members"]
    package let routes = [
        PageRoute("workspace", query: ["surface": .words(["requests"]), "owner_inbox_status": .words(["open", "all"]),
                                       "project_id": .project, "limit": .number(1...50), "cursor": .cursor], required: ["surface"]),
        // The shared Needs You page, which opens at this address, also reads the tickets of the owner.
        PageRoute("tickets", query: ["limit": .number(1...50), "filter": .text(4_000), "facets": .words(["none"])], required: ["filter"]),
        PageRoute("projects/{project}/triages", query: ["limit": .number(1...50), "cursor": .cursor, "members": .cursor]),
        PageRoute("projects/{project}/tickets/{id}/attachments"),
        PageRoute("agents/{id}/received", query: ["project_id": .project, "message_id": .id], required: ["project_id"], plainText: true),
    ]
    package let replyFields: Set<String> = [
        "schema_version", "project_id", "parent_id", "rows", "has_more", "next_cursor", "id", "task_id", "revision", "form_revision",
        "kind", "target_id", "round_id", "title", "status", "blocking", "created_at", "open_count", "snoozed_count", "answered_count",
        "review_count", "review_type_count", "members", "more_members", "version", "sha256", "preview",
        "tickets_page", "units", "counts", "scoped", "matched", "categories", "facets", "statuses", "tags", "epics", "triages",
    ]
    package let requests: [String: PageRequestRule] = [
        "typed": .init(["field", "value"], optional: ["place"], limits: ["value": 65_536], immediate: true),
        "open_ticket": .init(["task_id"], press: true), "slow": .init(), "show": .init(["project_id"]),
    ]

    package func accepts(_ address: PageAddress) -> Bool { address.query["limit"] != "49" }

    package func delivered(_ reply: PageValue, for address: PageAddress) throws {
        guard reply["title"].text != "refuse" else { throw PageRefusal() }
        shown += reply["rows"].rows
    }

    package func lists(_ file: PageFile) -> Bool {
        guard let wanted = file.attachment else { return false }
        return shown.contains { row in
            row["project_id"].id == file.project && row["task_id"].id == wanted.ticket && row["id"].id == wanted.id &&
                row["version"].text == file.version && row["sha256"].text == file.digest
        }
    }

    package func classes(of change: PageChange) -> [String] { change.family == "note" ? [] : ["needs_you"] }

    package func received(_ request: PageRequest) throws -> [String: String]? {
        guard request.kind == "typed" else { return nil }
        asked.append(request)
        return ["state": "held"]
    }

    package func perform(_ request: PageRequest) async throws -> [String: String] {
        if request.kind == "slow" { try await Task.sleep(for: .seconds(60)) }
        if request.kind == "show" { await reading() }
        asked.append(request)
        return [:]
    }

    package func offer(_ request: PageRequest) { offered.append(request.kind) }
    package func kept(of place: PageValue) -> String? { place["list"].text == "open" ? #"{"list":"open"}"# : nil }

    package func scope(to projects: [PageProject]) {
        self.projects = projects
        let left = Set(projects.map { PageID($0.id) })
        shown.removeAll { row in row["project_id"].id.map { !left.contains($0) } ?? true }
    }

    package func end() { ended = true }
}
