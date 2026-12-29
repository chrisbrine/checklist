import ChecklistTransport
import Foundation
import WebKit

/// What only Media review needs from the host: its own script, the size that a displayed row states, and the view for its strip.
@MainActor protocol HomeSurface: PageSurface {
    var script: String { get }
    var selection: String { get }
    func measured(_ key: AssetKey) throws -> (AssetKey, Int64?)
    func opened(_ page: WKWebView)
}

/// Media review of one project, the first page of the shared view.
@MainActor
final class MediaSurface: HomeSurface {
    let title = "Media review, read only"
    let project: PageProject
    private(set) var displayed = DisplayedFiles()
    private(set) var selection: String
    private var latest = 0
    weak var strip: StripSession?
    var proposal: (StripSelection) -> Void = { _ in }
    var sheet: (MediaSheet) -> Void = { _ in }
    private let round: String?
    var openTicket: (WatchID) -> Void = { _ in }
    var confirmTicket: (@escaping () -> Void) -> Void = { _ in }

    init(project: PageProject, selection: String = "", round: String? = nil) {
        (self.project, self.selection, self.round) = (project, selection, round)
    }

    var projects: [PageProject] { [project] }
    var start: [String: String] {
        var route = ["project": project.id, "tab": "media"]
        if let round {
            route["round"] = round
            if !selection.isEmpty { route["item"] = selection }
        }
        return route
    }
    let capabilities = ["chrome", "open_ticket", "frames", "round_sheets", "closer_look", "strip", "sight", "place"]
    var cursorNames: [String: String] { Self.cursorNames }
    var routes: [PageRoute] { Self.routes }
    var replyFields: Set<String> { Self.fields }
    var requests: [String: PageRequestRule] { Self.requests }
    var script: String { MediaScript.source }

    nonisolated static let cursorNames = ["next_cursor": "cursor", "more_directions": "directions", "more_tickets": "tickets"]
    nonisolated static let requests: [String: PageRequestRule] = [
        "open_ticket": .init(["project_id", "task_id"], press: true),
        "sheet": .init(["sheet", "round", "item"]), "inspect": .init(["round", "item", "target", "reference"]),
        "select": .init(["item"]),
        "proposal": .init(["round", "item", "target", "revision"]), "deselect": .init(),
        "sight": .init(["round", "item", "target", "state", "next", "heard"], immediate: true),
    ]

    nonisolated static let routes: [PageRoute] = [
        .init("projects/{project}"),
        .init("projects/{project}/tickets/{id}/attachments"),
        .init("workspace", query: ["surface": .words(["requests"]), "project_id": .project, "owner_inbox_kind": .words(["media"]),
                                   "limit": .words(["50"]), "cursor": .cursor],
              required: ["surface", "project_id", "owner_inbox_kind", "limit"]),
    ] + MediaRead.routes

    func accepts(_ address: PageAddress) -> Bool { MediaRead.accepts(address) }

    func delivered(_ reply: PageValue, for address: PageAddress) throws {
        let arguments = address.query.map { URLQueryItem(name: $0.key, value: $0.value) }
        try displayed.record(reply.raw, for: ProjectionQuery(NativeProjection.ownerWeb + address.path, arguments: arguments,
                                                             projectID: project.id))
    }

    func lists(_ file: PageFile) -> Bool { (try? measured(file.key)) != nil }

    func measured(_ key: AssetKey) throws -> (AssetKey, Int64?) {
        var key = key
        let size = try displayed.authorize(&key)
        return (key, size)
    }

    func classes(of change: PageChange) -> [String] {
        ProjectionInvalidationRules.changesMedia(change.family, kind: change.kind) ? ["needs_you", "media"] : []
    }

    func opened(_ page: WKWebView) {
        strip?.page = page
        (page as? MediaBrowser)?.stirred = { [weak strip] in strip?.stirred() }
    }
    func changed() { strip?.change() }
    func scope(to projects: [PageProject]) { if !projects.contains(where: { $0.id.opaqueID == project.id.opaqueID }) { end() } }
    func end() { displayed = DisplayedFiles(); strip?.end() }

    /// A note can only name the round that this page shows. Anything else is ignored, and the last good note stays.
    func kept(of place: PageValue) -> String? {
        guard let shown = displayed.media.header["id"].string.opaqueID, place["round"].text.opaqueID == shown else { return nil }
        return place.json(only: ["round", "item", "view", "options", "setAside", "group", "picks", "groups", "anchors"])
    }

    func received(_ request: PageRequest) -> [String: String]? {
        if request.kind == "sight" { return strip?.see(request.fields) ?? [:] }
        if ["proposal", "deselect"].contains(request.kind) {
            latest = request.number
            strip?.willSelect(request.fields)
        }
        return nil
    }

    private func ticket(_ request: PageRequest) throws -> WatchID {
        let id = request.text("task_id")
        guard request.kind == "open_ticket", request.text("project_id").opaqueID == project.id.opaqueID,
              NativeProjection.identifierValid(id), displayed.media.listsTicket(id.opaqueID) else { throw WatchIssue.denied }
        return WatchID(project.id, id)
    }

    func offer(_ request: PageRequest) {
        guard (try? ticket(request)) != nil else { return }
        confirmTicket { [weak self] in
            guard let self, let id = try? ticket(request) else { return }
            openTicket(id)
        }
    }

    func perform(_ request: PageRequest) async throws -> [String: String] {
        do {
            switch request.kind {
            case "open_ticket": openTicket(try ticket(request))
            case "deselect": clear(for: request)
            case "select": try changeSelection(request.text("item"))
            case "sheet": sheet(try displayed.media.sheet(request.fields))
            case "inspect": sheet(try displayed.media.inspect(request.fields, project: project.id, waiting: displayed.rows))
            case "proposal": try show(request)
            default: throw WatchIssue.denied
            }
        } catch {
            clear(for: request)
            throw error
        }
        return [:]
    }

    /// A newer selection keeps its card.
    private func clear(for request: PageRequest) {
        if latest == request.number { strip?.clear() }
    }

    private func show(_ request: PageRequest) throws {
        let (_, item) = try displayed.media.selection(request.fields)
        guard latest == request.number else { throw WatchIssue.denied }
        proposal(try StripSelection(request.fields, media: displayed.media, project: project.id))
        selection = item ?? ""
    }

    private func changeSelection(_ key: String) throws {
        guard key.hasPrefix("request:"), let pair = try JSONSerialization.jsonObject(with: Data(key.dropFirst(8).utf8)) as? [String],
              pair.count == 2, pair[0].opaqueID == project.id.opaqueID, pair[1].utf8.count <= 512,
              displayed.rows.contains(where: { $0["id"].string.opaqueID == pair[1].opaqueID }) else { throw WatchIssue.denied }
        selection = pair[1]
    }

    nonisolated static let fields: Set<String> = [
        "schema_version", "project_id", "parent_id", "rows", "item", "has_more", "next_cursor", "id", "selector",
        "name", "revision", "archived", "brief", "pinned_decisions", "text", "icon", "object_id", "version", "sha256",
        "open_count", "snoozed_count", "answered_count", "review_count", "review_type_count", "task_id", "form_revision",
        "kind", "target_id", "round_id", "title", "status", "blocking", "created_at", "originals", "review",
        "reference_id", "filename", "size", "candidate", "reference", "take", "place", "label", "round_title",
        "candidates", "frame_rate", "suggestion", "disposition", "note", "source", "author", "media_type", "display_name",
        "preview_available", "preview", "availability",
        "state", "enabled", "type_id", "type_title", "type_retired", "item_count", "waiting_count", "task", "status_name",
        "summary", "layout", "fields", "slots", "rubric", "direction_count", "directions", "more_directions",
        "context_changed", "cancel_reason", "predecessor_round_id", "result", "sent_at", "ticket_count", "tickets",
        "more_tickets", "unsent", "without_ticket", "loops", "review_in_draft", "frame_rate_field_id", "primary_slot_id",
        "reference_slot_ids", "choices", "truncated", "counts", "marks", "total", "shown", "pending", "accepted",
        "changes_requested", "needs_look", "stale", "excluded", "order", "published", "ready", "metadata", "group_path",
        "hint", "advice_count", "advised_candidates", "missing", "texts", "decision", "field_id", "value", "reason",
        "decided_at", "current", "advice", "follow_up", "item_id", "source_name", "task.key", "tickets.key",
    ]
}
