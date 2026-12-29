import ChecklistTestFixtures
import ChecklistTestViews
import Foundation
@testable import ChecklistSharedWeb
@testable import ChecklistTransport

extension Record where T == LoopbackHTTPS.Reply {
    /// Answers the request for the live changes, and keeps the answer so that the test can write into it.
    func open(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        guard request.path == "/v1/events" else { return false }
        reply.stream()
        reply.write(ActivityFrame.ready("ready-\(add(reply))"))
        return true
    }
}

/// Open requests of two projects, for the badge, the trusted strip and the shared page. An agent can change them, and a read can be held.
final class NeedsYouNetwork: @unchecked Sendable {
    /// The projects with an open request. The last value counts.
    let open = Record<[String]>()
    let streams = Record<LoopbackHTTPS.Reply>()
    /// Each value is one more form of the agent.
    let forms = Record<String>()
    /// The number of tickets that are assigned to the owner. The last value counts.
    let tickets = Record<Int>()
    /// The reads of single requests, the native ones and those of the page.
    let reads = HeldReplies(), pageReads = HeldReplies()
    /// The commands of the owner, and the replies to them.
    let sent = Record<String>(), replies = HeldReplies()
    private let gone = Record<String>()
    private let count: Int
    /// One question with a text as its answer, so the strip has a field at once.
    private let isShort: Bool
    private let blocks: Set<Int>

    /// `count`: so many requests in the project p, instead of one in each project. `blocks`: the ones that block work.
    init(_ projects: [String] = ["p"], count: Int = 0, blocks: Set<Int> = [], isShort: Bool = false) {
        (self.count, self.blocks, self.isShort) = (count, blocks, isShort)
        _ = open.add(projects)
        _ = tickets.add(1)
    }

    func tell(_ id: String, project: String, kind: String = "updated", record: String = "request-1") {
        streams.values.last?.write(ActivityFrame.change(id, cursor: id, project: project, entity: .init(id: record, kind: "request", revision: 12), kind: kind))
    }

    func revoke(_ project: String) {
        _ = gone.add(project)
        tell("revoked-" + project, project: project, kind: "grant_revoked")
    }

    private var projects: [String] { ["p", "q"].filter { !gone.values.contains($0) } }
    private var rows: [(project: String, number: Int)] {
        let readable = projects
        if count > 0 { return readable.contains("p") ? (1...count).map { (project: "p", number: $0) } : [] }
        return (open.values.last ?? []).filter { readable.contains($0) }.map { (project: $0, number: 1) }
    }

    func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        if streams.open(request, reply) { return true }
        if request.path.hasPrefix("/v1/commands/"), let id = request.fields["request_id"] as? String {
            _ = sent.add(request.path)
            replies.answer { OwnerFixture.accept(request, using: service, reply, data: ["request": ["id": id, "state": "answered"]]) }
            return true
        }
        let parts = request.path.split(separator: "/").map(String.init)
        let items = URLComponents(string: "?" + (request.query ?? ""))?.queryItems ?? []
        let start = items.first { $0.name == "cursor" }?.value.flatMap { Int($0.dropFirst(6)) } ?? 0
        let isWeb = parts.starts(with: ["v1", "owner", "web", "v1"])
        guard let data = isWeb ? web(Array(parts.dropFirst(4)), from: start) : native(request.path, parts, from: start) else { return false }
        let send = { OwnerFixture.respond(reply, data: data) }
        let isNativeRequest = parts.count == 5 && parts[3] == "requests", isPageRequest = isWeb && parts.contains("requests")
        if isNativeRequest { reads.answer(send) } else if isPageRequest { pageReads.answer(send) } else { send() }
        return true
    }

    private func next(_ start: Int) -> Any { start + 50 < rows.count ? "after-\(start + 50)" : NSNull() }

    private func native(_ path: String, _ parts: [String], from start: Int) -> [String: Any]? {
        if parts.count == 5, parts[1] == "projects", parts[3] == "requests" {
            let more = forms.values.count
            let question = ["id": "notes", "type": "text", "prompt": "What did you see?"]
            return ["request": requestRow(revision: 11 + more, form: 7 + more, withReview: false).merging(["project_id": parts[2], "id": parts[4]]) { $1 }
                .merging(isShort ? ["questions": [question], "file_requests": [[String: Any]]()] : [:]) { $1 }]
        }
        switch path {
        case "/v1/projects": return ["projects": projects.map { ["id": $0, "name": "Project \($0)", "grant_generation": "1"] }]
        case "/v1/orchestrator": return ["designation": NSNull()]
        case "/v1/workspace":
            let list = rows.dropFirst(start).prefix(50).map { row in
                fixtureEntry("request", "request-\(row.number)").merging(["project_id": row.project, "blocking": blocks.contains(row.number)]) { $1 }
            }
            return ["owner_inbox": ["version": 1, "status": "open", "actionable_count": rows.count, "has_more": next(start) is String, "next_cursor": next(start), "rows": list]]
        case "/v1/tickets": return ["schema_version": 1, "tickets_page": [
            "human_task_count": tickets.values.last ?? 0, "tasks": [], "triages": [], "ordinary_ids": [], "matched_count": 0, "scoped_count": 1,
            "next_cursor": NSNull(), "previous_cursor": NSNull(), "has_more": false, "statuses": [], "tags": [], "epics": [], "filter_triages": [],
        ]]
        default: return nil
        }
    }

    // MARK: - The projections of the shared page. Its list starts with the newest request.

    private func summary(_ project: String, _ number: Int) -> [String: Any] {
        ["id": "request-\(number)", "project_id": project, "task_id": "t", "revision": String(11 + forms.values.count), "form_revision": String(7 + forms.values.count),
         "kind": "request", "target_id": NSNull(), "round_id": NSNull(), "title": count > 0 ? "Question \(number)" : "Question of \(project)", "status": "open",
         "blocking": blocks.contains(number), "created_at": "2026-12-26T12:00:00Z"]
    }

    /// The answer of the real server for a ticket of the owner in a Triage, with artificial values. The Triage comes first.
    private let ownTicket = (try? JSONSerialization.jsonObject(with: Data("""
        [{"kind":"triage","triage":{"archived":false,"id":"batch","key":"PX-T9","matched_counts":[{"category":"queued","count":"1","name":"Queued"}],
          "member_count":"1","name":"Batch","orchestration":{"connection":"current","progress":null,"started_at":"2026-12-28T10:00:00+00:00","state":"active"},
          "orchestrator":{"current":true,"label":"Lead","provider":"claude"},"project_id":"p","purpose":"","revision":"1",
          "status_counts":[{"category":"queued","count":"1","name":"Queued"}],"status_name":"Queued","status_state":"uniform"}},
         {"kind":"ticket","ticket":{"active_progress":null,"active_progress_truncated":null,"actual_assignee":null,"archived":false,
          "created_at":"2026-12-28T10:00:00+00:00","entered_at":"2026-12-28T10:00:00+00:00","epic_id":null,"file_count":"1","id":"lamp","key":"PX-7",
          "kind":"work","order":null,"planned_assignee":"Owner","planned_kind":"human","priority":"normal","project_id":"p","readiness":"ready",
          "request_count":"0","revision":"1","status_category":"queued","status_id":"queued","status_name":"Queued","tags":[],"title":"Hang the new lamp",
          "trashed":false,"triage_id":"batch","updated_at":"2026-12-28T10:00:00+00:00","waiting_for_resource":null,"waits_count":"0","waits_ids":[],
          "waits_more":false}}]
        """.utf8)) as? [Any]) ?? []

    private func web(_ path: [String], from start: Int) -> [String: Any]? {
        if path == ["workspace"] {
            let order: [(project: String, number: Int)] = count > 0 ? rows.reversed() : rows
            let list = order.dropFirst(start).prefix(50).map { summary($0.project, $0.number) }
            return ["schema_version": 1, "project_id": NSNull(), "parent_id": NSNull(), "rows": list, "has_more": next(start) is String,
                    "next_cursor": next(start), "open_count": String(rows.count), "snoozed_count": "0", "answered_count": "0", "review_count": "0",
                    "review_type_count": "0"]
        }
        if path == ["tickets"] {
            let units = projects.contains("p") ? ownTicket : [], count = String(units.count / 2)
            return ["schema_version": 1, "tickets_page": [
                "project_id": NSNull(), "units": units, "counts": ["scoped": count, "matched": count, "categories": []],
                "facets": ["statuses": [], "tags": [], "epics": [], "triages": []], "has_more": false, "next_cursor": NSNull(),
            ]]
        }
        guard path.count == 4, path[2] == "requests", let number = Int(path[3].dropFirst(8)), let project = NativeProjection.projectID(selector: path[1]) else { return nil }
        func field(_ id: String, _ kind: String, _ options: [[String: Any]] = []) -> [String: Any] {
            ["id": id, "label": "Field \(id)", "kind": kind, "required": id != "choice", "multiple": false, "allow_custom": false, "options": options,
             "explains_file": false]
        }
        let fields = [field("notes", "text"), field("choice", "choice", [["id": "one", "label": "First"], ["id": "two", "label": "Second"]])]
        return ["schema_version": 1, "item": [
            "summary": summary(project, number).merging(["purpose": "question", "task_key": "PX-1", "requester": "Painter", "withheld": []]) { $1 },
            "description": forms.values.last ?? "Read this first.", "fields": fields, "answers": [], "target": NSNull(),
            "form_identity": String(repeating: String(1 + forms.values.count), count: 64),
            "protected": false, "actions": ["answer", "partial", "snooze", "cancel"], "withheld": [], "files": [], "forms": [], "answer_total": "0",
            "file_totals": ["submitted": "0", "earlier_request": "0", "earlier_review": "0"],
        ]]
    }
}
