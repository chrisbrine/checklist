import ChecklistTestFixtures
import Foundation
import ChecklistTestViews
@testable import ChecklistTransport

/// A project with two rounds of pictures. The newer one opens first. Three candidates share the width of a card, and
/// every third item has the same shape. So a card gets its real height only with its pictures. With directions the older
/// round has three groups of takes instead.
final class ReconnectNetwork: @unchecked Sendable {
    static let count = 80
    let streams = Record<LoopbackHTTPS.Reply>()
    /// Items that an agent or another window accepted in the meantime.
    let accepted = Record<Int>()
    /// The last value is the new name of the second action.
    let renamed = Record<String>()
    /// Items that left the round.
    let gone = Record<Int>()
    private let pictures: [Data]
    let historyOnly: Bool
    private let directions: Bool
    /// The app's own strip gets its round and its item too, so it stands below the page with its note.
    private let hasStrip: Bool
    private let grant = UUID().uuidString.lowercased()

    /// Action, direction and number of the takes. The second and the third one are both for North.
    private static let takes = [("Run", "N", 1), ("Walk", "N", 1), ("Walk", "N", 2)] + ["NE", "E", "SE", "S", "SW", "W", "NW"].map { ("Walk", $0, 1) } + [("Fly", "N", 1)]

    init(directions: Bool = false, historyOnly: Bool = false, hasStrip: Bool = false) throws {
        (self.historyOnly, self.hasStrip) = (historyOnly, hasStrip)
        self.directions = directions
        pictures = try [(200, 400), (400, 200), (300, 300)].map { try PageClip.sheet(width: $0, height: $1) }
    }

    func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        if streams.open(request, reply) { return true }
        if request.path.hasPrefix("/checklist-managed/") { return transfer(request, reply) }
        if request.path == "/v1/commands/media_original_read" { return lease(request, reply, service) }
        let parts = request.path.split(separator: "/").map(String.init), items = Self.arguments(request)
        guard let data = parts.starts(with: ["v1", "owner", "web"]) ? web(Array(parts.dropFirst(4)), items) : native(request.path, items) else { return false }
        OwnerFixture.respond(reply, data: data)
        return true
    }

    private static func arguments(_ request: LoopbackHTTPS.Request) -> [String: String] {
        let items = URLComponents(string: "?" + (request.query ?? ""))?.queryItems ?? []
        return Dictionary(items.map { ($0.name, $0.value ?? "") }) { $1 }
    }

    private func native(_ path: String, _ items: [String: String]) -> [String: Any]? {
        switch path {
        case "/v1/projects": ["projects": [["id": "p", "name": "Lantern", "grant_generation": "1"]]]
        case "/v1/orchestrator": ["designation": NSNull()]
        case "/v1/tickets", "/v1/projects/p/tickets":
            ["schema_version": 1, "tickets_page": [
                "tasks": [], "triages": [], "ordinary_ids": [], "matched_count": 0, "scoped_count": 1, "next_cursor": NSNull(),
                "previous_cursor": NSNull(), "has_more": false, "statuses": [], "tags": [], "epics": [], "filter_triages": [],
            ]]
        case "/v1/workspace":
            ["owner_inbox": ["version": 1, "status": "open", "actionable_count": 0, "has_more": false, "next_cursor": NSNull(), "rows": []]]
        case "/v1/queries/media_navigation": ["types": [["id": "looks", "title": "Looks", "project_id": "p", "enabled": !historyOnly]]]
        case "/v1/queries/media_item_get": items["item_id"].flatMap(Self.number).map { hasStrip ? stripItem($0) : original($0) }
        case "/v1/queries/media_round_header": hasStrip ? stripRound(items["round_id"] ?? "") : nil
        default: nil
        }
    }

    // MARK: - The projections of the shared page

    private func web(_ path: [String], _ items: [String: String]) -> [String: Any]? {
        if path == ["workspace"] {
            return page([], ["review_count": historyOnly ? "0" : "2", "review_type_count": historyOnly ? "0" : "1", "open_count": "0", "snoozed_count": "0", "answered_count": "0"])
        }
        guard path.starts(with: ["projects", "p1_70"]) else { return nil }
        switch Array(path.dropFirst(2)) {
        case []: return ["item": ["icon": NSNull()]]
        case ["media", "types"]:
            return page([["id": "art", "project_id": "p", "revision": "1", "title": "Art", "state": historyOnly ? "retired" : "adopted", "enabled": !historyOnly]])
        case ["media", "rounds"]: return page(historyOnly ? [] : [summary("newer"), summary("looks")])
        case let part where part.starts(with: ["media", "rounds"]): return round(part[2], Array(part.dropFirst(3)), items)
        default: return nil
        }
    }

    private func page(_ rows: [[String: Any]], _ more: [String: Any] = [:]) -> [String: Any] {
        ["schema_version": 1, "project_id": "p", "parent_id": NSNull(), "rows": rows, "has_more": false, "next_cursor": NSNull()].merging(more) { $1 }
    }

    private func members(_ round: String) -> [Int] {
        round == "looks" ? (0..<(directions ? Self.takes.count : Self.count)).filter { !gone.values.contains($0) } : [200, 201]
    }
    private func disposition(_ item: Int) -> String {
        (directions ? [1, 10].contains(item) : item % 4 == 0) || accepted.values.contains(item) ? "accepted" : "pending"
    }
    private func action(_ item: Int) -> String {
        guard directions, item < Self.takes.count else { return "" }
        return Self.takes[item].0 == "Walk" ? renamed.values.last ?? "Walk" : Self.takes[item].0
    }
    private func facts(_ item: Int) -> [[String: Any]] {
        guard directions, item < Self.takes.count else { return [] }
        let values = ["character": "Grub", "animation_label": action(item), "direction": Self.takes[item].1, "take": String(Self.takes[item].2)]
        return values.map { ["field_id": $0, "value": $1] }
    }

    private func summary(_ round: String) -> [String: Any] {
        ["id": round, "project_id": "p", "revision": "1", "type_id": "art", "type_title": "Art", "type_retired": historyOnly, "title": round.capitalized,
         "state": "open", "item_count": String(members(round).count), "waiting_count": String(members(round).count { disposition($0) == "pending" }),
         "task": NSNull(), "created_at": "2026-12-25T10:00:00Z"]
    }

    private func round(_ id: String, _ part: [String], _ items: [String: String]) -> [String: Any]? {
        guard ["newer", "looks"].contains(id) else { return nil }
        let view = Self.view(items["filter"]), wanted = view["dispositions"] as? [String] ?? []
        let same = ((view["same_as"] as? [String: Any])?["item_id"] as? String).flatMap(Self.number)
        let rows = members(id).filter { item in
            (wanted.isEmpty || wanted.contains(disposition(item))) && same.map { action($0) == action(item) } != false
        }
        if part.count == 2, part[0] == "items", let item = Self.number(part[1]), members(id).contains(item) {
            return ["schema_version": 1, "item": ["summary": row(item, in: id), "advice": [], "follow_up": NSNull()]]
        }
        switch part {
        case []: return ["schema_version": 1, "item": header(id)]
        case ["counts"]:
            let item = items["item_id"].flatMap(Self.number)
            return ["schema_version": 1, "item": ["project_id": "p", "round_id": id, "counts": counts(id, rows.count),
                                                  "item": item.map { ["id": "i\($0)", "shown": rows.contains($0)] as Any } ?? NSNull()]]
        case ["items"]:
            let start = items["cursor"].flatMap { Int($0.dropFirst()) } ?? 0, end = min(start + 50, rows.count), more = end < rows.count
            return page(rows[start..<end].map { row($0, in: id) }, [
                "parent_id": id, "has_more": more, "next_cursor": more ? "c\(end)" : NSNull(), "counts": counts(id, rows.count), "marks": [],
            ])
        default: return nil
        }
    }

    private static func view(_ filter: String?) -> [String: Any] {
        guard let filter else { return [:] }
        let text = filter.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        let data = Data(base64Encoded: text + String(repeating: "=", count: (4 - text.count % 4) % 4)) ?? Data()
        return (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] ?? [:]
    }

    private func counts(_ round: String, _ shown: Int) -> [String: Any] {
        let all = members(round), pending = all.count { disposition($0) == "pending" }
        return ["total": String(all.count), "shown": String(shown), "pending": String(pending), "accepted": String(all.count - pending),
                "changes_requested": "0", "needs_look": "0", "stale": "0", "excluded": "0"]
    }

    private func header(_ round: String) -> [String: Any] {
        ["summary": summary(round), "slots": [["id": "image", "label": "Picture", "kind": "image"]], "rubric": "",
         "fields": !directions ? [] : ["character", "animation_label", "direction", "take"].map { ["id": $0, "label": $0, "kind": "short_text", "choices": []] },
         "layout": ["kind": directions ? "video_compare" : "image_compare", "loops": directions, "review_in_draft": false, "frame_rate": NSNull(), "frame_rate_field_id": NSNull(),
                    "primary_slot_id": "image", "reference_slot_ids": []],
         "direction_count": "0", "directions": [], "more_directions": NSNull(), "context_changed": false, "cancel_reason": NSNull(),
         "predecessor_round_id": NSNull(),
         "result": ["sent_at": NSNull(), "ticket_count": "0", "tickets": [], "more_tickets": NSNull(), "unsent": "0", "without_ticket": "0"]]
    }

    private func row(_ item: Int, in round: String) -> [String: Any] {
        let picture = pictures[item % 3]
        return ["id": "i\(item)", "project_id": "p", "round_id": round, "revision": "1", "target_id": "t\(item)", "title": "Look \(1000 + item)",
                "order": String(item), "disposition": disposition(item), "ready": true, "published": true, "metadata": facts(item), "group_path": [],
                "hint": NSNull(), "task": NSNull(), "advice_count": 0, "advised_candidates": [],
                "review": ["round_title": round, "candidates": 3, "frame_rate": NSNull(), "suggestion": NSNull()],
                "originals": (1...3).map { candidate -> [String: Any] in
                    ["reference_id": Self.reference(item, candidate), "version": "1", "filename": "look-\(candidate).png", "sha256": picture.sha256,
                     "size": String(picture.count), "candidate": candidate, "reference": NSNull(), "take": true]
                },
                "missing": [], "texts": [], "decision": NSNull()]
    }

    // MARK: - The pictures, over the native lease

    private static func number(_ id: String) -> Int? { Int(id.dropFirst()) }
    private static func reference(_ item: Int, _ candidate: Int) -> String { String(format: "00000000-0000-4000-8000-%011d%d", item, candidate) }
    /// The item and the candidate of a reference.
    private static func place(_ reference: some StringProtocol) -> (Int, Int)? { Int(reference.suffix(12)).map { ($0 / 10, $0 % 10) } }

    private func original(_ item: Int) -> [String: Any] {
        let picture = pictures[item % 3]
        let originals = (1...3).map { candidate -> [String: Any] in
            let id = Self.reference(item, candidate)
            return ["reference_id": id, "object_id": id, "object_version": 1, "name": "look-\(candidate).png", "size": picture.count,
                    "sha256": picture.sha256, "availability": "available"]
        }
        return ["id": "i\(item)", "project_id": "p", "round_id": item < 200 ? "looks" : "newer", "revision": 1, "published": true,
                "target": ["id": "t\(item)"], "originals": originals,
                "candidates": originals.enumerated().map { ["id": "c\($0)", "slots": [$1]] as [String: Any] }]
    }

    private func stripItem(_ item: Int) -> [String: Any] {
        let plain = original(item), ids = (1...3).map { "c\($0)" }
        let slots = (plain["originals"] as? [[String: Any]] ?? []).map { $0.merging(["slot_id": "image"]) { $1 } }
        return plain.merging([
            "publication_ready": true, "disposition": disposition(item), "owner_dispositions": ["accepted", "changes_requested", "needs_look", "excluded"],
            "candidates": zip(ids, slots).map { ["id": $0, "slots": [$1]] as [String: Any] },
            "target": ["id": "t\(item)", "title": "Look \(1000 + item)", "revision": 1, "review_basis_signature": fixtureDigest, "candidate_ids": ids,
                       "attachment_reference_ids": [String](), "manifest_id": "manifest", "metadata": [String: Any]()],
        ]) { $1 }
    }

    private func stripRound(_ round: String) -> [String: Any] {
        ["id": round, "project_id": "p", "type_id": "art", "title": round.capitalized, "state": "open", "revision": 1, "observed_context_token": "context",
         "attention": [[String: Any]](), "manifest": ["id": "manifest", "digest": fixtureDigest],
         "type_revision": ["schema": ["layout": ["kind": "image_compare", "loop": false, "review_in_draft": true, "primary_slot_id": "image", "reference_slot_ids": [String]()],
                                      "slots": [["id": "image", "label": "Picture"]], "fields": [[String: Any]]()]]]
    }

    private func lease(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        guard let id = request.fields["reference_id"] as? String, let (item, candidate) = Self.place(id) else { return false }
        let picture = pictures[item % 3], expires = ISO8601DateFormatter().string(from: Date().addingTimeInterval(180))
        OwnerFixture.respond(reply, data: [
            "lease_id": UUID().uuidString.lowercased(), "expires_at": expires, "reference_id": id,
            "attachment": ["id": id, "name": "look-\(candidate).png", "object_version": 1, "size": picture.count, "sha256": picture.sha256],
            "transfer": ["url": service.origin.description + "/checklist-managed/projects/p/" + id + "?shape=fixture", "headers": ["x-checklist-grant": grant],
                         "expires_at": expires],
        ])
        return true
    }

    private func transfer(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        guard request.headers["x-checklist-grant"] == grant, let (item, _) = Self.place(request.path) else { return false }
        // Late, so that the page has to hold its place while the cards change their height.
        DispatchQueue.global().asyncAfter(deadline: .now() + 0.08) { [self] in
            reply.send(200, bytes: pictures[item % 3], headers: ["Cache-Control": "no-store"])
        }
        return true
    }
}
