import ChecklistOwner
import ChecklistTransport
import Foundation
import XCTest
@testable import ChecklistTestFixtures
@testable import ChecklistWorkspaceProjectAdmin

final class ProjectService: Sendable {
    let revisions = Record<Int>()
    let ticketRevisions = Record<Int>()
    let effects = Record<String>()
    let lost = Record<Bool>()
    let interrupted = Record<Bool>()
    let absent = Record<String>()
    let authoritative = Record<Bool>()

    private var project: [String: Any] {
        ["id": "alpine", "revision": revisions.values.last ?? 7, "name": "Alpine", "key_prefix": "AL",
         "archived": false, "policy": ["agent_rule_changes": "owner_only", "routing_preset": "shared",
                                      "review_requirements": [String: Any]()] as [String: Any],
         "workspace_binding": ["label": "Builds", "revision": 2, "root_ref": "secret-ref"]]
    }

    private var taxonomy: [String: Any] {
        let statuses: [[String: Any]] = ["Working", "Testing", "Done"].enumerated().map { index, name in
            ["id": "record-\(index)", "name": name, "sort_order": index, "revision": index + 1, "project_id": "alpine",
             "category": index == 2 ? "done" : "active", "color": "teal"]
        }
        return ["project_id": "alpine", "statuses": statuses, "tags": []]
    }

    func route(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        switch request.path {
        case "/v1/projects/alpine/settings":
            var settings = project
            settings["archived"] = nil
            settings["policy"] = ["agent_rule_changes": "owner_only"]
            OwnerFixture.respond(reply, data: settings)
        case "/v1/projects/alpine/taxonomy": OwnerFixture.respond(reply, data: taxonomy)
        case "/v1/projects": OwnerFixture.respond(reply, data: ["projects": [project]])
        case "/v1/projects/alpine/tickets": tickets(request, reply)
        default:
            guard request.path.hasPrefix("/v1/commands/") else { return false }
            if request.method == "GET" { result(request, reply) }
            else { commit(request, reply, service) }
        }
        return true
    }

    private func result(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) {
        if let id = effects.values.first, request.path == "/v1/commands/" + id {
            reply.json(OwnerFixture.receipt(id, data: project), headers: ["Cache-Control": "no-store"])
        } else if let id = absent.values.first, request.path == "/v1/commands/" + id {
            let headers = authoritative.values.last == true ? ["Cache-Control": "no-store"] : [:]
            reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: headers)
        } else { reply.end() }
    }

    private func tickets(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) {
        let ticket: [String: Any] = ["id": "t1", "project_id": "alpine", "status_id": "record-0",
                                     "title": "Repaint", "key": "AL-1", "revision": ticketRevisions.values.last ?? 4]
        let empty: [String: Any] = ["tasks": [], "has_more": false]
        if request.query?.contains("filter=") == true { OwnerFixture.respond(reply, data: ["tickets_page": empty]) }
        else if request.query?.contains("archived=true") == true { OwnerFixture.respond(reply, data: empty) }
        else { OwnerFixture.respond(reply, data: ["tasks": [ticket], "has_more": false]) }
    }

    private func commit(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) {
        guard let id = request.headers["checklist-command-id"], service.verifiesCommand(request, projectIDInBody: true)
        else { return OwnerFixture.refuseOwnerProof(reply) }
        if interrupted.values.last == true {
            absent.add(id)
            return reply.end()
        }
        effects.add(id)
        if lost.values.last == true { return reply.end() }
        var data = project
        if request.path == "/v1/commands/policy_propose" {
            data = ["project_id": "alpine", "project_revision": 7, "id": UUID().uuidString.lowercased(),
                    "mode": "future_attempts", "digest": String(repeating: "a", count: 64), "affected_tasks": []]
        }
        reply.json(OwnerFixture.receipt(id, data: data), headers: ["Cache-Control": "no-store"])
    }
}

@MainActor
final class TestPrompts: ProjectPrompts {
    var connected = true
    var agree = true
    var onConfirmation: () -> Void = {}
    var messages: [String] = []
    var folder: URL?

    override func confirm(_ title: String, project: String, summary: String) -> Bool {
        messages.append(summary)
        onConfirmation()
        return agree
    }

    override func choose(folder: Bool) -> URL? { folder ? self.folder : nil }

    func desk(_ client: ChecklistClient) -> ProjectAdminDesk {
        let desk = ProjectAdminDesk(client: client, projectID: "alpine", authorized: { self.connected }, refresh: {})
        desk.prompts = self
        return desk
    }
}
