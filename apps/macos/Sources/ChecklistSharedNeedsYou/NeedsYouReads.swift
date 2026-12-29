import ChecklistSharedWeb
import Foundation

/// The six reads of the page, and every name that may stand in a reply.
enum NeedsYouReads {
    /// The open tickets that are assigned to the owner, byte for byte as the native count asks for them.
    static let ownTickets = Data((#"{"view":{"group_by":"status","order_by":"manual","planned_assignee":"human","#
        + #""status_filter":"all","surface":"tickets","tag_filter":"all"}}"#).utf8).base64EncodedString()
        .replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")
    static let kinds: Set<String> = ["submitted", "earlier_request", "earlier_review"]

    static let routes: [PageRoute] = {
        let list: [String: PageRule] = ["limit": .number(1...50), "cursor": .cursor], one = "projects/{project}/requests/{id}"
        return [
            PageRoute("workspace", query: list.merging([
                "surface": .words(["requests"]), "project_id": .project, "text": .text(4_000),
                "owner_inbox_status": .words(["open", "snoozed", "answered", "all"]),
            ]) { $1 }, required: ["surface"]),
            PageRoute("tickets", query: list.merging(["filter": .words([ownTickets]), "facets": .words(["none"])]) { $1 },
                      required: ["filter", "facets"]),
            PageRoute(one, query: ["more": .words(["1"])]),
            PageRoute(one + "/answers", query: list),
            PageRoute(one + "/files", query: list.merging(["kind": .words(kinds)]) { $1 }, required: ["kind"]),
            PageRoute(one + "/recipients", query: list.merging(["answer": .id]) { $1 }, required: ["answer"]),
        ]
    }()

    static let fields: Set<String> = [
        // Every page and the list of requests
        "schema_version", "project_id", "parent_id", "rows", "has_more", "next_cursor", "item", "open_count", "snoozed_count",
        "answered_count", "review_count", "review_type_count", "id", "task_id", "revision", "form_revision", "kind", "target_id",
        "round_id", "title", "status", "purpose", "task_key", "requester", "withheld", "blocking", "created_at",
        // One request, its form and its answers
        "summary", "description", "fields", "answers", "target", "form_identity", "protected", "actions", "task_title", "command",
        "files", "file_totals", "forms", "answer_total", "label", "required", "multiple", "allow_custom", "options", "explains_file",
        "text", "expected", "reason", "has_folder", "origin", "values", "action", "complete", "explanation", "form", "recipients",
        "recipient_total", "field_id", "choice_ids", "result", "custom_text", "display_name", "manifest_id",
        // Files and receivers
        "attachment_id", "name", "version", "sha256", "size", "media_type", "kept", "recorded_at", "submitted", "earlier_request",
        "earlier_review", "place", "state", "request_id", "answer_id",
        // Your tickets
        "tickets_page", "units", "ticket", "counts", "scoped", "matched", "categories", "category", "count", "facets", "statuses", "tags",
        "epics", "triages", "ticket.key", "status_id", "status_name", "status_category", "readiness", "priority", "epic_id", "triage_id",
        "planned_assignee", "actual_assignee", "waiting_for_resource", "active_progress", "active_progress_truncated", "color", "archived",
        "updated_at", "order", "retired", "sort_order",
        // The server puts the Triage of a ticket before the ticket. The page draws none, but its decoder needs the whole record.
        "triage", "triage.key", "status_state", "member_count", "orchestrator", "provider", "current",
    ]

    /// A media take shares the record of a request. Your tickets shows the key, the title and the state, and has no filter. The decoder of the
    /// page reads an answer without any of these. A name that it needs belongs into `fields`, also when nothing of it is drawn.
    static let unused: Set<String> = [
        "originals", "review",
        "source", "trashed", "status_reason", "waits_for", "waits_count", "waits_ids", "waits_more", "request_count", "file_count",
        "entered_at", "planned_kind", "quiet_after", "matched_counts", "status_counts", "orchestration", "sources",
    ]

    private static let ticket = ["tickets", "needs_you"], note = ["history", "needs_you"], names = ["tickets", "taxonomy"]
    private static let families: [String: [String]] = [
        "request": ["needs_you"], "human_request": ["needs_you"], "task": ticket, "ticket": ticket, "attachment": ticket,
        "object": ticket, "review": ticket, "review_request": ticket, "finding": ticket, "manifest": ticket,
        "message": note, "delivery": note, "conversation": note, "status": names, "tag": names, "taxonomy": names,
        "session": ["agents"], "project": ["projects"], "project_settings": ["projects"],
        // Nothing of these stands on the page.
        "agent": [], "attempt": [], "backup": [], "batch": [], "browser_reader": [], "direction": [], "epic": [], "group": [],
        "integration": [], "machine": [], "orchestrator": [], "policy": [], "relation": [], "restore": [], "triage": [], "workspace": [],
    ]

    /// The page may read once too often and never once too little. So a family that nobody knows here counts for everything.
    static func classes(_ family: String?, kind: String) -> [String] {
        if family?.hasPrefix("media_") == true { return [] }
        return families[family ?? kind] ?? ["needs_you", "tickets", "history", "agents", "taxonomy", "projects"]
    }
}

/// What the replies of this view named. A request of the page is checked against this and never against its own words.
struct NeedsYouShown {
    private struct Detail {
        /// The fields that take an edit: true for a choice, false for words. A file field takes none.
        var choices: [String: Bool] = [:]
        var versions: NeedsYouVersions?
        var files: [String: [NeedsYouFile?]] = [:]
    }
    private static let kept = 8
    private(set) var requests = Set<NeedsYouRequest>()
    private(set) var tickets = Set<NeedsYouRequest>()
    private var details: [NeedsYouRequest: Detail] = [:]
    private var order: [NeedsYouRequest] = []

    func hasTicket(_ id: PageID, in project: PageID) -> Bool { tickets.contains(.init(project: project, id: id)) }
    func isChoice(_ field: String, of request: NeedsYouRequest) -> Bool? { details[request]?.choices[field] }
    /// Those of the newest reply about this request.
    func versions(of request: NeedsYouRequest) -> NeedsYouVersions? { details[request]?.versions }
    func file(_ list: String, _ place: Int, of request: NeedsYouRequest) -> NeedsYouFile? {
        guard let files = details[request]?.files[list], files.indices.contains(place) else { return nil }
        return files[place]
    }
    func lists(_ file: PageFile) -> Bool {
        details.contains { request, detail in
            request.project == file.project && detail.files.values.joined().contains { $0?.matches(file) == true }
        }
    }

    mutating func keep(_ projects: Set<PageID>) {
        requests = requests.filter { projects.contains($0.project) }
        tickets = tickets.filter { projects.contains($0.project) }
        order.removeAll { !projects.contains($0.project) }
        details = details.filter { projects.contains($0.key.project) }
    }

    /// A reply that names something else than what was asked is refused whole.
    mutating func record(_ reply: PageValue, for address: PageAddress) throws {
        guard address.path.first == "projects", address.path.count >= 4, let project = address.project else { return try list(reply) }
        let request = NeedsYouRequest(project: project, id: PageID(address.path[3]))
        guard address.path.count == 5 else { return try detail(reply["item"], of: request) }
        guard reply["project_id"].id == project, reply["parent_id"].id == request.id else { throw PageRefusal() }
        switch address.path[4] {
        case "files": try files(reply, of: request, address)
        case "recipients":
            guard reply["request_id"].id == request.id, let asked = address.query["answer"], reply["answer_id"].id == PageID(asked)
            else { throw PageRefusal() }
        default: break
        }
    }

    private mutating func list(_ reply: PageValue) throws {
        for row in reply["rows"].rows {
            guard let project = row["project_id"].id, let id = row["id"].id else { throw PageRefusal() }
            requests.insert(.init(project: project, id: id))
            if let ticket = row["task_id"].id { tickets.insert(.init(project: project, id: ticket)) }
        }
        for unit in reply["tickets_page"]["units"].rows where unit["kind"].text != "triage" {
            guard let project = unit["ticket"]["project_id"].id, let id = unit["ticket"]["id"].id else { throw PageRefusal() }
            tickets.insert(.init(project: project, id: id))
        }
    }

    private mutating func detail(_ item: PageValue, of request: NeedsYouRequest) throws {
        let summary = item["summary"]
        guard summary["project_id"].id == request.project, summary["id"].id == request.id else { throw PageRefusal() }
        requests.insert(request)
        if let ticket = summary["task_id"].id { tickets.insert(.init(project: request.project, id: ticket)) }
        var detail = details[request] ?? Detail()
        detail.versions = summary["revision"].text.flatMap { revision in
            summary["form_revision"].text.map { NeedsYouVersions(revision: revision, form: $0) }
        }
        detail.choices = [:]
        for field in item["fields"].rows {
            guard let id = field["id"].text, let kind = field["kind"].text, !["file", "directory"].contains(kind) else { continue }
            detail.choices[id] = kind != "text"
        }
        detail.files["target"] = item["files"].rows.map(NeedsYouFile.init)
        details[request] = detail
        order.removeAll { $0 == request }
        order.append(request)
        if order.count > Self.kept { details[order.removeFirst()] = nil }
    }

    private mutating func files(_ reply: PageValue, of request: NeedsYouRequest, _ address: PageAddress) throws {
        guard let kind = address.query["kind"], reply["kind"].text == kind else { throw PageRefusal() }
        let rows = reply["rows"].rows.map(NeedsYouFile.init)
        let before = address.query["cursor"] == nil ? [] : details[request]?.files[kind] ?? []
        details[request]?.files[kind] = before + rows
    }
}
