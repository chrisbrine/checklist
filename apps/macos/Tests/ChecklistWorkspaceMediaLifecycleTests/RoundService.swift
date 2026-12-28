import ChecklistTransport
import Foundation
import XCTest
@testable import ChecklistTestFixtures

final class RoundService: Sendable {
    enum Scenario: Sendable {
        case superseded, withReceipt, confirmedFailure
        case withdrawal, noLinks, wrongProject, relinked, newDigest, closed, afterFirst
        case missingCharacter, withoutTakes, absence, ambiguous, decided, unicodeRoutes, missedApply
    }

    let options = Record<Scenario>()
    let additionalRoute = Record<OwnerFixture.Route>()
    let state: String
    let changes = Record<Int>()
    let sends = Record<String>()
    let lose = Record<String>()
    let posted = Record<String>()
    let lookupAvailable = Record<Bool>()
    let failed = Record<Int>()
    let groupID = UUID().uuidString.lowercased()
    let replacement = UUID().uuidString.lowercased()
    let reserved = (0...1).map { _ in UUID().uuidString.lowercased() }
    let chunks = (0...1).map { _ in UUID().uuidString.lowercased() }
    let followUp: Bool

    init(_ state: String = "open", followUp: Bool = false) {
        self.state = state
        self.followUp = followUp
    }

    func fixture(presence: @escaping @Sendable () -> Void = {}) throws -> OwnerFixture {
        try OwnerFixture(onPresence: presence) { [self] request, reply, service in
            if additionalRoute.values.last?(request, reply, service) == true { return true }
            if let response = read(request) {
                OwnerFixture.respond(reply, data: response)
                return true
            }
            if request.method == "GET", let id = posted.values.first, request.path == "/v1/commands/" + id {
                lookup(id, reply: reply)
                return true
            }
            guard request.method == "POST", request.path.hasPrefix("/v1/commands/media_") else { return false }
            return respond(request, reply, service)
        }
    }

    private func lookup(_ id: String, reply: LoopbackHTTPS.Reply) {
        if lookupAvailable.values.last == false { reply.send(503); return }
        if options.values.contains(.confirmedFailure) {
            reply.json(OwnerFixture.receipt(id, data: ["state": "failed"]), headers: ["Cache-Control": "no-store"])
        } else if options.values.contains(.absence) {
            reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: ["Cache-Control": "no-store"])
        } else if options.values.contains(.ambiguous) {
            reply.send(404)
        } else {
            reply.json(OwnerFixture.receipt(id, data: ["id": "round"]), headers: ["Cache-Control": "no-store"])
        }
    }

    private func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        let command = request.path.components(separatedBy: "/").last ?? ""
        let id = request.headers["checklist-command-id"] ?? ""
        let apply = command == "media_bulk_apply"
        guard service.verifiesCommand(request, projectIDInBody: true, commandIDInBody: apply) else {
            OwnerFixture.refuseOwnerProof(reply)
            return true
        }
        sends.add(command)
        if apply { posted.add(id) }
        if lose.values.contains(command), !apply || posted.values.count == 1 {
            if !apply { posted.add(id) }
            reply.send(503)
        } else {
            reply.json(OwnerFixture.receipt(id, data: response(command)))
        }
        return true
    }

    private func read(_ request: LoopbackHTTPS.Request) -> [String: Any]? {
        switch request.path {
        case "/v1/queries/media_round_header": return header
        case "/v1/queries/media_item_page": return ["round_id": "round", "rows": [row(0), row(1)], "has_more": false]
        case "/v1/queries/media_bulk_selection": return selected(request)
        case "/v1/queries/media_bulk_get":
            if request.query?.contains("operation_id=" + replacement) == true { return replacementOperation }
            return operation
        case "/v1/queries/media_rework_preview": return rework
        case "/v1/projects/p/epics": return ["groups": [["id": "epic", "project_id": "p", "name": "Paint"]]]
        case "/v1/projects/p/tickets": return ["tasks": [["id": "ticket", "key": "ART-1", "project_id": "p", "title": "Art"]]]
        case "/v1/queries/media_round_deletion_get":
            return ["project_id": "p", "round_id": "round", "deleted": true, "counts": ["file": 2]]
        default: return resultRead(request.path)
        }
    }

    private func response(_ command: String) -> [String: Any] {
        switch command {
        case "media_bulk_prepare": operation
        case "media_round_send_result" where options.values.contains(.unicodeRoutes):
            ["sends": ["ART-1", "ART-2"].map { ["task_key": $0, "delivery_state": "queued"] }]
        case "media_round_send_result":
            ["sends": [["task_key": options.values.contains(.withdrawal) ? "ART-2" : "ART-1", "delivery_state": "queued"]]]
        default: ["id": "round"]
        }
    }

    private var header: [String: Any] {
        var data: [String: Any] = ["id": "round", "project_id": "p", "title": "Painted skies", "revision": changes.values.last ?? 9,
         "state": state, "observed_context_token": "private-observation", "task_id": "ticket",
         "task": ["id": "ticket", "key": "ART-1"], "manifest": ["id": "manifest", "digest": fixtureDigest],
         "type_revision": ["schema": ["fields": [["id": "location"]]]],
         "closure_readiness": ["pending": 0, "stale": 0, "missing_follow_up": 0], "closure_readiness_blockers": []]
        if options.values.contains(.withdrawal) {
            data["last_result_sent"] = ["sends": [
                ["task_id": "ticket", "task_key": "ART-1", "decision_ids": ["unchanged"]],
                ["task_id": "B", "task_key": "ART-2", "decision_ids": ["before"]],
            ]]
        }
        if options.values.contains(.unicodeRoutes) { unicodeLinks(&data) }
        if options.values.contains(.noLinks) { data["task_id"] = nil; data["task"] = nil }
        return data
    }

    private func row(_ index: Int) -> [String: Any] {
        var data: [String: Any] = ["id": "item-\(index)", "target_id": "target-\(index)", "title": "Sky \(index)",
                                   "revision": 2, "disposition": "pending", "group_path": [["field_id": "location", "value": "West"]]]
        if options.values.contains(.withdrawal) {
            data["decision_id"] = index == 1 ? "withdrawal" : "unchanged"
            data["disposition"] = index == 1 ? "pending" : "accepted"
        }
        if options.values.contains(.decided) {
            data["disposition"] = "accepted"
            data["decision_id"] = "accepted"
        }
        if options.values.contains(.missingCharacter) {
            let character: Any = index == 0 ? NSNull() as Any : "Mira"
            data["group_path"] = [["field_id": "character", "value": character],
                                  ["field_id": "animation_label", "value": "Walk"]]
        }
        if followUp {
            data["disposition"] = "changes_requested"
            data["decision_id"] = "decision-\(index)"
        }
        return data
    }

    private func entry(_ index: Int) -> [String: Any] {
        ["item_id": "item-\(index)", "title": "Sky \(index)", "target_id": "target-\(index)", "expected_revision": 2,
         "review_basis_signature": fixtureDigest, "disposition": "pending", "candidate_ids": options.values.contains(.withoutTakes) ? [] : ["take-\(index)"]]
    }

    private func selected(_ request: LoopbackHTTPS.Request) -> [String: Any] {
        let parts = URLComponents(string: "https://example.test/?" + (request.query ?? ""))
        let filter = parts?.queryItems?.first { $0.name == "filter" }?.value ?? ""
        var base = filter.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        base += String(repeating: "=", count: (4 - base.count % 4) % 4)
        let args = Data(base64Encoded: base).flatMap { try? JSONDecoder().decode(WatchValue.self, from: $0) }
        guard let items = args?["item_ids"].array, !items.isEmpty else { return selection }
        var data = selection
        data["entries"] = [0, 1].filter { items.contains(.string("item-\($0)")) }.map(entry)
        data["selected_count"] = items.count
        return data
    }

    private var selection: [String: Any] {
        let changed = options.values.contains(.relinked) || (options.values.contains(.afterFirst) && !posted.values.isEmpty)
        return ["round_id": "round", "expected_revision": changed ? 10 : 9, "observed_context_token": "private-observation",
         "state": options.values.contains(.closed) ? "closed" : state,
         "manifest_id": "manifest", "manifest_digest": options.values.contains(.newDigest) ? String(repeating: "b", count: 64) : fixtureDigest,
         "context_attention": false, "selected_count": 2,
         "unpublished": 0, "entries": [entry(0), entry(1)]]
    }

    private var rework: [String: Any] {
        var data = selection
        data["epic_id"] = "epic"
        data["preview_digest"] = "private-preview"
        data["items"] = [["item_id": "item-0", "decision_id": "decision-0", "target_id": "target-0",
                          "expected_revision": 2, "action": "reuse", "task_id": "ART-1"]]
        return data
    }

    private var replacementOperation: [String: Any] {
        ["id": replacement, "project_id": "p", "round_id": "round", "action": ["disposition": "accepted"],
         "chunk_results": [], "counts": ["uncommitted": 0]]
    }

    private var operation: [String: Any] {
        if options.values.contains(.superseded) { return supersededOperation }
        let count = max(0, posted.values.count - (options.values.contains(.missedApply) ? 1 : 0))
        let parts: [[String: Any]] = [0, 1].map { index in
            ["id": chunks[index], "command_id": reserved[index], "items": [entry(index)],
             "state": count > index ? (failed.values.contains(index) ? "failed" : "committed") : "uncommitted"]
        }
        return ["id": groupID, "project_id": "p", "round_id": "round", "manifest_id": "manifest",
                "action": ["disposition": "accepted"], "intent": ["observed_context_token": "private-observation",
                    "expected_revision": 9, "round_id": "round", "manifest_id": "manifest", "manifest_digest": fixtureDigest],
                "failed_item_ids": failed.values.map { "item-\($0)" },
                "chunk_results": parts, "counts": ["uncommitted": 2 - count], "selection": [entry(0), entry(1)]]
    }
}
