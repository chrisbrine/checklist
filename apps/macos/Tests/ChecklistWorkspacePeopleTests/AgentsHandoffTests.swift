import ChecklistWorkspacePeople
import Foundation
import XCTest
@testable import ChecklistSharedWeb

@MainActor
class AgentCase: XCTestCase {
    let desk = SpyPeopleDesk(), source = ScriptedPeopleSource()
    lazy var surface = AgentsSurface(projects: PeopleHarness.projects, desk: desk)
    lazy var context = PeopleHarness.reads(for: surface, source: source)
    let project = "project_id=\(PeopleHarness.alpha.selector)"
    let note = ["sheet": "send_note", "project_id": "proj-alpha", "session_id": "session-1"]
    let control = ["sheet": "grant", "project_id": "proj-alpha", "machine_id": "machine-1", "session_id": "session-1"]

    @discardableResult func load(_ path: String, _ data: String) async throws -> Wire {
        await source.setJSON(data)
        return try await context.0.read("/v1/agents" + path, validator: "")
    }
    func prepare(_ roster: String = PeopleHarness.rosterJSON()) async throws {
        await surface.prepare()
        try await load("/roster?view=work", roster)
        try await load("/session-1/received?\(project)", PeopleHarness.receivedJSON())
    }
    func address(_ path: String) throws -> PageAddress {
        let url = "/v1/agents" + path
        return PageAddress(url, route: try NativeProjection.route(url, in: surface.routes))
    }
    func ask(_ fields: [String: String], _ kind: String = "native_sheet", allowed: Bool = true) async throws {
        do {
            _ = try await PeopleHarness.ask(kind, fields, on: surface, scope: context.1)
            XCTAssertTrue(allowed, "\(kind) \(fields)")
        } catch { if allowed { throw error } }
    }
}

final class AgentsHandoffTests: AgentCase {
    func testCapabilitiesPressRulesAndUnknownOperationRefusal() async throws {
        desk.enabledSheets = []
        await surface.prepare()
        XCTAssertFalse(surface.capabilities.contains("native_sheet"))
        desk.enabledSheets = ["send_note", "project_settings", "t3_open"]
        try await prepare()
        XCTAssertEqual(Set(surface.capabilities).intersection(["send_note", "project_settings", "t3_open", "native_sheet"]), ["native_sheet", "send_note"])
        XCTAssertEqual(surface.requests.filter(\.value.press).keys.sorted(), ["native_sheet", "open_project", "open_ticket", "open_triage", "open_work"])
        for kind in ["message_send", "machine_revoke", "t3_start", "open_t3"] { try await ask(["project_id": "proj-alpha"], kind, allowed: false) }
        try await ask(["sheet": "project_settings", "project_id": "proj-alpha"], allowed: false)
    }

    func testComposerHandoffEnforcesCurrentSessionAndOpenTicket() async throws {
        try await prepare()
        for id: String? in [nil, "task-8"] {
            var fields = note
            fields["task_id"] = id
            try await ask(fields)
            XCTAssertEqual(desk.openedComposers.last, PeopleNoteTarget(project: PageID("proj-alpha"), session: PageID("session-1"), ticket: id.map(PageID.init), sessionLabel: "Session 1"))
        }
        for change in [["session_id": "session-u"], ["task_id": "task-9"], ["task_id": "task-10"], ["task_id": "forged"],
                       ["machine_id": "machine-1"], ["task_id": "task-7"], ["task_id": ""]] {
            try await ask(note.merging(change) { $1 }, allowed: false)
        }
        try await ask(note.filter { $0.key != "session_id" }, allowed: false)
        XCTAssertEqual(desk.openedComposers.count, 2)
    }

    func testComputerControlHandoffsForGrantRenameAndRevoke() async throws {
        try await prepare()
        for sheet in ["grant", "rename", "revoke"] { try await ask(control.merging(["sheet": sheet]) { $1 }) }
        XCTAssertEqual(desk.openedComputers.map(\.action), [.grant, .rename, .revoke])
        XCTAssertEqual(desk.openedComputers.first?.nameSource, .verified)
        for change in [["machine_id": "unknown", "session_id": "session-u"], ["session_id": "session-u"], ["session_id": ""],
                       ["project_id": "proj-beta"], ["machine_id": "forged"], ["task_id": "task-7"]] {
            try await ask(control.merging(change) { $1 }, allowed: false)
        }
        for key in ["session_id", "machine_id"] { try await ask(control.filter { $0.key != key }, allowed: false) }
    }

    private func switchDuringValidation(_ fields: [String: String]) async throws {
        let sibling = #"{"id":"other","project_id":"proj-alpha","machine_id":"machine-1","label":"Other","provider":"codex","lifecycle":"active","role":"worker","observation":"observed"}"#
        try await prepare(PeopleHarness.rosterJSON().replacingOccurrences(of: #""session_count":"1""#, with: #""session_count":"2""#)
            .replacingOccurrences(of: #"{"id":"session-1""#, with: sibling + #",{"id":"session-1""#))
        let path = "/other/received?\(project)", other = try address(path)
        surface.offer(PageRequest(kind: "native_sheet", fields: fields, view: UUID(), number: 1))
        let offer = try XCTUnwrap(desk.offers.first)
        desk.beforeRevalidate = { [surface] in XCTAssertTrue(surface.accepts(other)) }
        try await ask(fields, allowed: false)
        desk.beforeRevalidate = {}
        try await load(path, PeopleHarness.receivedJSON(session: "other"))
        offer.1()
        try await ask(fields.merging(["session_id": "other"]) { $1 })
        await Task.yield()
    }

    func testNativeButtonExpiresOnASelectionChangeWithinOneComputer() async throws {
        try await switchDuringValidation(control)
        XCTAssertEqual(desk.openedComputers.map(\.session), [PageID("other")])
    }

    func testStandaloneAndOfferedNoteExpireOnSwitch() async throws {
        try await switchDuringValidation(note)
        XCTAssertEqual(desk.checkedNotes.map(\.session), [PageID("session-1"), PageID("other")])
        XCTAssertEqual(desk.openedComposers.map(\.session), [PageID("other")])
        XCTAssertNil(desk.openedComposers.first?.ticket)
        try await ask(note.merging(["session_id": "other", "task_id": "task-8"]) { $1 })
        XCTAssertEqual(desk.openedComposers.last?.ticket, PageID("task-8"))
    }

    func testNavigationFreshRevalidationMidFlightRevocationAndOffers() async throws {
        try await prepare()
        let alpha = ["project_id": "proj-alpha"]
        try await ask(alpha, "open_project")
        for (kind, key, id) in [("open_ticket", "task_id", "task-7"), ("open_triage", "triage_id", "triage-1"), ("open_work", "session_id", "session-1")] {
            try await ask(alpha.merging([key: id]) { $1 }, kind)
            try await ask(alpha.merging([key: "forged"]) { $1 }, kind, allowed: false)
        }
        try await ask(["project_id": "proj-foreign"], "open_project", allowed: false)
        desk.failRevalidation = true
        try await ask(["project_id": "proj-alpha", "task_id": "task-7"], "open_ticket", allowed: false)
        desk.failRevalidation = false
        surface.offer(PageRequest(kind: "open_ticket", fields: ["project_id": "proj-alpha", "task_id": "forged"], view: UUID(), number: 1))
        surface.offer(PageRequest(kind: "open_triage", fields: ["project_id": "proj-alpha", "triage_id": "triage-1"], view: UUID(), number: 2))
        XCTAssertEqual(desk.offers.map(\.0), ["Open Triage"])
        desk.beforeRevalidate = { [surface] in surface.scope(to: [PeopleHarness.beta]) }
        try await ask(control.merging(["sheet": "revoke"]) { $1 }, allowed: false)
        desk.beforeRevalidate = {}
        desk.offers.first?.1()
        await Task.yield()
        XCTAssertTrue(desk.openedComputers.isEmpty)
        XCTAssertEqual(desk.openedProjects, [PageID("proj-alpha")])
        XCTAssertEqual([desk.openedTickets.count, desk.openedTriages.count, desk.openedWork.count], [1, 1, 1])
    }

    func testReopenedTicketRestoresComposer() async throws {
        try await prepare()
        let reply = note.merging(["task_id": "task-9"]) { $1 }
        try await ask(reply, allowed: false)
        try await load("/session-1/received?\(project)", PeopleHarness.receivedJSON().replacingOccurrences(of: "done", with: "active"))
        try await ask(reply)
        XCTAssertEqual(desk.openedComposers.map(\.ticket), [PageID("task-9")])
    }

    func testLegacyDeskCannotDropTicketOrBypassValidation() async throws {
        let legacy = BaselineBridgeDesk()
        surface = AgentsSurface(projects: PeopleHarness.projects, desk: legacy)
        try await prepare()
        try await ask(note.merging(["task_id": "task-8"]) { $1 }, allowed: false)
        try await ask(control, allowed: false)
        XCTAssertTrue(legacy.sheetsOpened.isEmpty)
    }

    func testExactReceivedGroupAndFreshValidation() async throws {
        try await prepare(PeopleHarness.rosterJSON().replacingOccurrences(of: "ended", with: "active"))
        let reply = note.merging(["task_id": "task-8"]) { $1 }
        try await ask(reply.merging(["session_id": "session-u"]) { $1 }, allowed: false)
        XCTAssertTrue(desk.checkedNotes.isEmpty)
        desk.failRevalidation = true
        try await ask(reply, allowed: false)
        XCTAssertEqual(desk.checkedNotes.first?.ticket, PageID("task-8"))
        desk.failRevalidation = false
        try await load("/session-1/received?\(project)", PeopleHarness.receivedJSON().replacingOccurrences(of: "active", with: "canceled"))
        try await ask(reply, allowed: false)
        XCTAssertEqual(desk.checkedNotes.count, 1)
        XCTAssertTrue(desk.openedComposers.isEmpty)
    }
}

/// Proves source compatibility with CL-904's baseline `PeopleDesk` methods alone.
@MainActor
private final class BaselineBridgeDesk: PeopleDesk {
    var sheetsOpened: [String] = []
    func sheets() async -> Set<String> { ["send_note", "grant"] }
    func keep(_ projects: Set<PageID>) { _ = projects }
    func reread() {}
    func openProject(_ project: PageID) { _ = project }
    func openTicket(_ ticket: PageID, in project: PageID) { _ = (ticket, project) }
    func openTriage(_ triage: PageID, in project: PageID) { _ = (triage, project) }
    func openWork(session: PageID, in project: PageID) { _ = (session, project) }
    func openSheet(_ sheet: String, project: PageID?, machine: PageID?, session: PageID?) {
        sheetsOpened.append("\(sheet):\(project?.text ?? ""):\(machine?.text ?? ""):\(session?.text ?? "")")
    }
    func offer(_ title: String, action: @escaping @MainActor () -> Void) { _ = (title, action) }
}
