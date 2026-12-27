import AppKit
import ChecklistEditPanels
import ChecklistTicketIntents
import ChecklistTransport
import Foundation
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTestFixtures
@testable import ChecklistTestViews

@MainActor
func assertTrue(_ value: Bool, _ message: String = "", file: StaticString = #filePath, line: UInt = #line) {
    XCTAssertTrue(value, message, file: file, line: line)
}

@MainActor
func assertFalse(_ value: Bool, _ message: String = "", file: StaticString = #filePath, line: UInt = #line) {
    XCTAssertFalse(value, message, file: file, line: line)
}

@MainActor
func typeIntoField(_ text: String, field: NSTextField) {
    field.stringValue = text
    field.delegate?.controlTextDidChange?(Notification(name: NSControl.textDidChangeNotification, object: field))
}

func makeSavedAssignmentDraftData(revision: Int = 5, reason: String = "Saved assignment draft") throws -> Data {
    let payload: [String: Any] = [
        "revision": ["project": "p", "task": "t1", "version": revision],
        "existing": ["kind": "unassigned"],
        "choice": ["owner": [String: Any]()],
        "reason": reason,
    ]
    return try JSONSerialization.data(withJSONObject: payload)
}

struct EditTestServerState {
    var revision: Int = 5
    var statusID = "st-queued"
    var statusName = "Queued"
    var statusCategory = "queued"
    var readiness = "draft"
    var priority = "normal"
    var brief = "Expected outcome for CL-918."
    var epicID: String? = "epic-1"
    var tagIDs: [String] = ["tag-existing"]
    var plannedAssignee: [String: Any] = ["kind": "unassigned"]
    var archived = false
    var trashed = false
    var locked = false
    var failNextCommandWith503 = false
}

private enum EditTestFixtures {
    static func epicRow(id: String) -> [String: Any] {
        let map: [String: (String, String, Int)] = [
            "epic-1": ("CL-E1", "Foundation", 2),
            "epic-2": ("CL-E2", "Daily Edits", 3),
            "epic-3": ("CL-E3", "Capture Flow", 4),
        ]
        let info = map[id] ?? ("CL-E9", id, 1)
        return [
            "id": id, "kind": "epic", "project_id": "p", "key": info.0,
            "name": info.1, "archived": false, "revision": info.2,
        ]
    }

    static func projectRow() -> [String: Any] {
        [
            "id": "p", "name": "Checklist", "key": "CL", "archived": false,
            "capture_defaults": [
                "enabled_kinds": ["work", "bug", "playtest", "question"],
                "default_kind": "work",
                "starter_overrides": [["kind": "bug", "brief_hint": "Include reproduction steps"]],
            ],
        ]
    }

    static func ticketRow(_ state: EditTestServerState) -> [String: Any] {
        var row: [String: Any] = [
            "id": "t1", "project_id": "p", "key": "CL-918", "title": "Change a ticket in two presses",
            "brief": state.brief, "revision": state.revision, "status_id": state.statusID,
            "status_name": state.statusName, "status_category": state.statusCategory,
            "readiness": state.readiness, "priority": state.priority, "tag_ids": state.tagIDs,
            "planned_assignee": state.plannedAssignee, "archived": state.archived,
            "trashed": state.trashed, "purged": false, "acceptance": [],
        ]
        if let epicID = state.epicID { row["epic_id"] = epicID }
        if state.locked { row["active_attempt_id"] = "att-1" }
        return row
    }

    static func taxonomyData() -> [String: Any] {
        [
            "statuses": [
                ["project_id": "p", "id": "st-queued", "name": "Queued", "category": "queued", "retired": false],
                ["project_id": "p", "id": "st-blocked", "name": "Blocked", "category": "blocked", "retired": false],
                ["project_id": "p", "id": "st-parked", "name": "Parked", "category": "parked", "retired": false],
                ["project_id": "p", "id": "st-active", "name": "In progress", "category": "active", "retired": false],
            ],
            "tags": [
                ["project_id": "p", "id": "tag-existing", "name": "Existing", "retired": false],
                ["project_id": "p", "id": "tag-ui", "name": "UI", "retired": false],
                ["project_id": "p", "id": "tag-retired", "name": "Legacy", "retired": true],
            ],
        ]
    }

    static func policyData() -> [String: Any] {
        [
            "revision": 9,
            "policy": [
                "allowed_providers": ["codex", "claude", "gemini"],
                "roles": ["implementer": ["providers": ["codex", "claude", "gemini"]]],
            ],
        ]
    }

    static func sessionsData() -> [String: Any] {
        [
            "sessions": [
                ["id": "sess-gemini-1", "project_id": "p", "state": "active", "provider": "gemini",
                 "label": "Gemini Neon", "authorization_generation": "4"],
                ["id": "sess-codex-1", "project_id": "p", "state": "active", "provider": "codex",
                 "label": "Codex Worker", "authorization_generation": "2"],
                ["id": "sess-ended", "project_id": "p", "state": "ended", "provider": "gemini",
                 "label": "Old Gemini", "authorization_generation": "1"],
            ],
        ]
    }
}

/// Scripted loopback Checklist server for `ChecklistEditPanelsTests`.
final class EditTestServer: @unchecked Sendable {
    private let lock = NSLock()
    let signatures = Record<Int>()
    let heldCommands = HeldReplies()

    private var state = EditTestServerState()
    private var settledByCommandID: [String: [String: Any]] = [:]

    func configure(_ mutate: (inout EditTestServerState) -> Void) {
        lock.withLock { mutate(&state) }
    }

    func makeFixture() throws -> OwnerFixture {
        try OwnerFixture(onPresence: { [signatures] in signatures.add(1) }) { [self] request, reply, service in
            route(request, reply: reply, service: service)
        }
    }

    @MainActor
    func withPermittedSession(
        _ body: (OwnerFixture, TicketEditReceiptStore) async throws -> Void
    ) async throws {
        let fixture = try makeFixture()
        try await fixture.withSession { _ in
            fixture.device.permit()
            try await body(fixture, TicketEditReceiptStore())
        }
    }

    @MainActor
    func withStatusModel(
        displayed: DisplayedRevision,
        _ body: (OwnerFixture, TicketEditReceiptStore, StatusQuickPanelModel) async throws -> Void
    ) async throws {
        let fixture = try makeFixture()
        try await fixture.withSession { _ in
            fixture.device.permit()
            let receipts = TicketEditReceiptStore()
            let session = EditPanelSession(client: fixture.client, displayed: displayed, receipts: receipts)
            let model = StatusQuickPanelModel(session: session)
            await model.load()
            try await body(fixture, receipts, model)
        }
    }

    private func route(
        _ request: LoopbackHTTPS.Request,
        reply: LoopbackHTTPS.Reply,
        service: ScriptedService
    ) -> Bool {
        if request.method == "GET" { return routeGet(request, reply: reply) }
        if request.method == "POST", request.path.hasPrefix("/v1/commands/") {
            return routeCommand(request, reply: reply, service: service)
        }
        return false
    }

    private func routeGet(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply) -> Bool {
        switch request.path {
        case "/v1/projects":
            OwnerFixture.respond(reply, data: ["projects": [EditTestFixtures.projectRow()]])
        case "/v1/projects/p/settings":
            OwnerFixture.respond(reply, data: EditTestFixtures.projectRow())
        case "/v1/projects/p/tickets/t1":
            let row = lock.withLock { EditTestFixtures.ticketRow(state) }
            OwnerFixture.respond(reply, data: ["task": row])
        case "/v1/projects/p/tickets/t1/relations":
            OwnerFixture.respond(reply, data: ["relations": [], "aliases": []])
        case "/v1/projects/p/taxonomy":
            OwnerFixture.respond(reply, data: EditTestFixtures.taxonomyData())
        case "/v1/projects/p/policy":
            OwnerFixture.respond(reply, data: EditTestFixtures.policyData())
        case "/v1/projects/p/sessions":
            OwnerFixture.respond(reply, data: EditTestFixtures.sessionsData())
        case "/v1/projects/p/epics":
            respondEpics(request, reply: reply)
        default:
            return routeCommandPoll(request, reply: reply)
        }
        return true
    }

    private func routeCommandPoll(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply) -> Bool {
        guard request.path.hasPrefix("/v1/commands/") else { return false }
        let id = String(request.path.dropFirst("/v1/commands/".count))
        guard let payload = lock.withLock({ settledByCommandID[id] }) else { return false }
        reply.json(OwnerFixture.receipt(id, data: payload))
        return true
    }

    private func routeCommand(
        _ request: LoopbackHTTPS.Request,
        reply: LoopbackHTTPS.Reply,
        service: ScriptedService
    ) -> Bool {
        let method = String(request.path.dropFirst("/v1/commands/".count))
        let commandID = request.headers["checklist-command-id"] ?? ""
        heldCommands.answer { [self] in
            let response = applyCommand(method: method, commandID: commandID, fields: request.fields)
            if response.send503 {
                reply.send(503)
                return
            }
            OwnerFixture.accept(request, using: service, reply, data: response.data)
        }
        return true
    }

    private func applyCommand(
        method: String,
        commandID: String,
        fields: [String: Any]
    ) -> (data: [String: Any], send503: Bool) {
        lock.withLock {
            if method == "attachment_cleanup_preview" {
                let preview: [String: Any] = [
                    "project_id": "p", "task_id": "t1", "task_revision": state.revision,
                    "cleanup_preview_id": UUID().uuidString.lowercased(),
                    "clean_bytes": 120, "retained_bytes": 400, "held_bytes": 0, "holds": [],
                ]
                return (preview, false)
            }
            if method == "group_membership" {
                if let dest = fields["epic_id"] as? String { state.epicID = dest }
                state.revision += 1
                let group = EditTestFixtures.epicRow(id: state.epicID ?? "epic-2")
                settledByCommandID[commandID] = group
                return (group, consume503Locked())
            }
            if method == "task_create" {
                let created: [String: Any] = [
                    "id": "new-t1", "project_id": "p", "epic_id": fields["epic_id"] as? String ?? "epic-1",
                ]
                settledByCommandID[commandID] = created
                return (created, consume503Locked())
            }
            mutateTicketLocked(method: method, fields: fields)
            let updated = ["task": EditTestFixtures.ticketRow(state)]
            settledByCommandID[commandID] = updated
            return (updated, consume503Locked())
        }
    }

    private func consume503Locked() -> Bool {
        let drop = state.failNextCommandWith503
        state.failNextCommandWith503 = false
        return drop
    }

    private func mutateTicketLocked(method: String, fields: [String: Any]) {
        state.revision += 1
        if method == "task_transition" {
            mutateTransitionLocked(fields)
        } else if method == "task_archive" {
            state.archived = (fields["action"] as? String) == "archive"
        } else if method == "task_edit", let patch = fields["patch"] as? [String: Any] {
            if let r = patch["readiness"] as? String { state.readiness = r }
            if let p = patch["priority"] as? String { state.priority = p }
            if let t = patch["tag_ids"] as? [String] { state.tagIDs = t }
            if let a = patch["planned_assignee"] as? [String: Any] { state.plannedAssignee = a }
        }
    }

    private func mutateTransitionLocked(_ fields: [String: Any]) {
        let action = fields["action"] as? String
        if action == "cancel" {
            (state.statusID, state.statusName, state.statusCategory) = ("st-canceled", "Canceled", "canceled")
        } else if action == "reopen" {
            (state.statusID, state.statusName, state.statusCategory) = ("st-queued", "Queued", "queued")
        } else if let target = fields["target_status_id"] as? String {
            state.statusID = target
            state.statusName = target == "st-blocked" ? "Blocked" : "Queued"
            state.statusCategory = target == "st-blocked" ? "blocked" : "queued"
        }
    }

    private func respondEpics(_ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply) {
        let query = request.query ?? ""
        if query.contains("epic_id=epic-1") {
            OwnerFixture.respond(reply, data: ["groups": [EditTestFixtures.epicRow(id: "epic-1")]])
        } else if query.contains("epic_id=epic-2") {
            OwnerFixture.respond(reply, data: ["groups": [EditTestFixtures.epicRow(id: "epic-2")]])
        } else if query.contains("epic_id=epic-3") {
            OwnerFixture.respond(reply, data: ["groups": [EditTestFixtures.epicRow(id: "epic-3")]])
        } else if query.contains("cursor=page-2") {
            OwnerFixture.respond(reply, data: ["groups": [EditTestFixtures.epicRow(id: "epic-3")]])
        } else {
            OwnerFixture.respond(reply, data: [
                "groups": [EditTestFixtures.epicRow(id: "epic-1"), EditTestFixtures.epicRow(id: "epic-2")],
                "next_cursor": "page-2",
            ])
        }
    }
}
