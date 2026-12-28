@testable import ChecklistTestFixtures
import ChecklistTransport
import Foundation

final class IntakeFixture: Sendable {
    let revisions = Record<Int>()
    let plans = Record<String>()
    let published = Record<String>()
    let capture = Record<[String]>()
    let itemCommand = Record<String>()
    let drop = Record<Bool>()
    let active = Record<Bool>()
    let retired = Record<Bool>()

    var type: [String: Any] {
        ["id": "type", "project_id": "p", "title": "Scenes", "state": retired.values.last == true ? "retired" : "adopted",
         "enabled": retired.values.last != true,
         "revision": 2, "adopted_revision_id": "old", "draft_revision_id": "rev",
         "observed_type_token": "private-observation", "draft_revision": ["id": "rev", "schema": ["name": "Story"]]]
    }

    var round: [String: Any] {
        let slots = [["id": "first", "label": "Take"], ["id": "second", "label": "Alternate"]]
        let intakes = active.values.last == true ? [["id": "intake", "state": "partial"]] : []
        return ["id": "round", "title": "Forest", "project_id": "p", "type_id": "type",
                "state": retired.values.last == true ? "canceled" : "draft",
                "revision": revisions.values.last ?? 1, "observed_context_token": "private-round",
                "type_revision": ["schema": ["slots": slots, "fields": [["id": "character"]]]], "intakes": intakes]
    }

    var plan: [String: Any] {
        let done = !capture.values.isEmpty
        let rows = [row("left", "include", done), row("ignored", "skip", false), row("finished", "include", true)]
        return ["id": "intake", "project_id": "p", "round_id": "round", "state": done ? "captured" : "partial",
                "revision": done ? 3 : 2, "plan_id": "frozen", "confirmed_plan_id": "frozen", "row_count": rows.count,
                "plan": ["id": "frozen", "intake_id": "intake", "digest": plans.values.last ?? fixtureDigest],
                "rows": rows, "has_more": false, "skipped_row_ids": ["ignored"],
                "committed_row_ids": done ? ["left", "finished"] : ["finished"], "remaining_row_ids": done ? [] : ["left"]]
    }

    private func row(_ id: String, _ disposition: String, _ done: Bool) -> [String: Any] {
        ["id": id, "title": "Bird", "disposition": disposition, "capture_state": done ? "committed" : "uncommitted",
         "project_id": "p", "intake_id": "intake", "round_id": "round", "slot_id": "first"]
    }

    private var preview: [String: Any] {
        let basis = published.values.last ?? fixtureDigest
        let item: [String: Any] = ["item_id": "one", "title": "First take", "publication_ready": true,
                                   "expected_revision": 1, "target_id": "draft", "review_basis_signature": basis]
        return ["round": round, "items": [item], "has_more": false,
                "selection": ["item_count": 1, "digest": fixtureDigest, "window": "private-window"]]
    }

    private var item: [String: Any] {
        ["id": "one", "title": "First take", "revision": 1, "project_id": "p", "round_id": "round"]
    }

    func serve(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        switch request.path {
        case "/v1/queries/media_navigation": OwnerFixture.respond(reply, data: ["types": [type], "revision": 1])
        case "/v1/queries/media_type_get": OwnerFixture.respond(reply, data: type)
        case "/v1/queries/media_round_header": OwnerFixture.respond(reply, data: round)
        case "/v1/queries/media_round_page": OwnerFixture.respond(reply, data: ["rows": [round], "offset": 0, "has_more": false])
        case "/v1/queries/media_item_get": OwnerFixture.respond(reply, data: item)
        case "/v1/queries/media_intake_get": OwnerFixture.respond(reply, data: plan)
        case "/v1/commands/media_publication_preview": OwnerFixture.respond(reply, data: preview)
        case "/v1/projects/p/tickets":
            let ticket: [String: Any] = ["id": "t", "title": "Ticket", "project_id": "p", "key": "EX-1", "revision": 1]
            OwnerFixture.respond(reply, data: ["tasks": [ticket]])
        default: return effect(request, reply, service)
        }
        return true
    }

    private func effect(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        switch request.path {
        case "/v1/commands/media_type_adopt":
            OwnerFixture.accept(request, using: service, reply, data: type)
        case "/v1/commands/media_item_link_task":
            OwnerFixture.accept(request, using: service, reply, data: item)
        case "/v1/commands/media_item_create":
            guard service.verifiesCommand(request, projectIDInBody: true) else { return false }
            let id = request.headers["checklist-command-id"] ?? ""
            itemCommand.add(id)
            if drop.values.last == true { reply.drop() }
            else { reply.json(OwnerFixture.receipt(id, data: item)) }
        case "/v1/commands/media_intake_capture":
            capture.add(request.fields["row_ids"] as? [String] ?? [])
            OwnerFixture.accept(request, using: service, reply, data: plan)
        case "/v1/commands/media_intake_preview", "/v1/commands/media_intake_revise":
            OwnerFixture.accept(request, using: service, reply, data: plan)
        case "/v1/commands/media_round_publish":
            let manifest: [String: Any] = ["id": "manifest", "digest": fixtureDigest, "item_count": 1]
            OwnerFixture.accept(request, using: service, reply, data: [
                "id": "round", "project_id": "p", "state": "open", "manifest": manifest
            ])
        default:
            guard let id = itemCommand.values.last, request.path == "/v1/commands/" + id else { return false }
            reply.json(OwnerFixture.receipt(id, data: item), headers: ["Cache-Control": "no-store"])
        }
        return true
    }
}
