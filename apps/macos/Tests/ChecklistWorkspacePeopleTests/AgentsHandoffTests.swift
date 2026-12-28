import ChecklistWorkspacePeople
import Foundation
import XCTest
@testable import ChecklistSharedWeb

@MainActor
final class AgentsHandoffTests: XCTestCase {
    private let alphaSel = PeopleHarness.alpha.selector

    private func preparedSurface(sheets: Set<String> = ["send_note", "grant", "rename", "revoke"]) async throws
        -> (AgentsSurface, SpyPeopleDesk, PageScope)
    {
        let desk = SpyPeopleDesk()
        desk.enabledSheets = sheets
        let (surface, scope) = try await load(desk, from: ScriptedPeopleSource())
        return (surface, desk, scope)
    }

    private func load(_ desk: any PeopleDesk, from source: ScriptedPeopleSource) async throws -> (AgentsSurface, PageScope) {
        let surface = AgentsSurface(projects: PeopleHarness.projects, desk: desk)
        await surface.prepare()
        let (reads, scope) = PeopleHarness.reads(for: surface, source: source)
        await source.setJSON(PeopleHarness.rosterJSON())
        _ = try await reads.read("/v1/agents/roster?view=work&limit=50", validator: "")
        await source.setJSON(PeopleHarness.receivedJSON())
        _ = try await reads.read("/v1/agents/session-1/received?project_id=\(alphaSel)&limit=50", validator: "")
        return (surface, scope)
    }

    func testCapabilitiesPressRulesAndUnknownOperationRefusal() async throws {
        let (emptySurface, _, scope) = try await preparedSurface(sheets: [])
        XCTAssertFalse(emptySurface.capabilities.contains("native_sheet"))
        let (filteredSurface, _, _) = try await preparedSurface(sheets: ["send_note", "project_settings", "t3_open"])
        XCTAssertTrue(filteredSurface.capabilities.contains("native_sheet"))
        XCTAssertTrue(filteredSurface.capabilities.contains("send_note"))
        XCTAssertFalse(filteredSurface.capabilities.contains("project_settings"))
        XCTAssertFalse(filteredSurface.capabilities.contains("t3_open"))
        XCTAssertEqual(
            emptySurface.requests.filter(\.value.press).keys.sorted(),
            ["native_sheet", "open_project", "open_ticket", "open_triage", "open_work"]
        )
        for (kind, fields) in [
            ("message_send", ["project_id": "proj-alpha"]),
            ("machine_revoke", ["project_id": "proj-alpha"]),
            ("t3_start", ["project_id": "proj-alpha"]),
            ("open_t3", ["project_id": "proj-alpha"]),
            ("native_sheet", ["sheet": "project_settings", "project_id": "proj-alpha"]),
        ] {
            do { _ = try await PeopleHarness.ask(kind, fields, on: filteredSurface, scope: scope); XCTFail(kind) } catch {}
        }
    }

    func testComposerHandoffEnforcesCurrentSessionAndOpenTicket() async throws {
        let (surface, desk, scope) = try await preparedSurface()
        _ = try await PeopleHarness.ask(
            "native_sheet",
            ["sheet": "send_note", "project_id": "proj-alpha", "session_id": "session-1"],
            on: surface, scope: scope
        )
        _ = try await PeopleHarness.ask(
            "native_sheet",
            ["sheet": "send_note", "project_id": "proj-alpha", "session_id": "session-1", "task_id": "task-8"],
            on: surface, scope: scope
        )
        XCTAssertEqual(desk.openedComposers, [
            PeopleNoteTarget(project: PageID("proj-alpha"), session: PageID("session-1"), ticket: nil, sessionLabel: "Session 1"),
            PeopleNoteTarget(project: PageID("proj-alpha"), session: PageID("session-1"), ticket: PageID("task-8"), sessionLabel: "Session 1"),
        ])

        // Ended session, closed ticket, unknown-status ticket, forged ticket, and machine_id on composer must refuse.
        for fields in [
            ["sheet": "send_note", "project_id": "proj-alpha", "session_id": "session-u"],
            ["sheet": "send_note", "project_id": "proj-alpha", "session_id": "session-1", "task_id": "task-9"],
            ["sheet": "send_note", "project_id": "proj-alpha", "session_id": "session-1", "task_id": "task-10"],
            ["sheet": "send_note", "project_id": "proj-alpha", "session_id": "session-1", "task_id": "forged"],
            ["sheet": "send_note", "project_id": "proj-alpha", "session_id": "session-1", "machine_id": "machine-1", "session_id": "session-1"],
            ["sheet": "send_note", "project_id": "proj-alpha", "session_id": "session-1", "task_id": "task-7"],
            ["sheet": "send_note", "project_id": "proj-alpha", "session_id": "session-1", "task_id": ""],
            ["sheet": "send_note", "project_id": "proj-alpha"],
        ] {
            do { _ = try await PeopleHarness.ask("native_sheet", fields, on: surface, scope: scope); XCTFail("\(fields)") } catch {}
        }
    }

    func testComputerControlHandoffsForGrantRenameAndRevoke() async throws {
        let (surface, desk, scope) = try await preparedSurface()
        for sheet in ["grant", "rename", "revoke"] {
            _ = try await PeopleHarness.ask(
                "native_sheet",
                ["sheet": sheet, "project_id": "proj-alpha", "machine_id": "machine-1", "session_id": "session-1"],
                on: surface, scope: scope
            )
        }
        XCTAssertEqual(desk.openedComputers.map(\.action), [.grant, .rename, .revoke])
        XCTAssertEqual(desk.openedComputers.first?.nameSource, .verified)

        // Unknown computer, mismatched session computer, forged computer, and task_id on computer control must refuse.
        for fields in [
            ["sheet": "revoke", "project_id": "proj-alpha", "machine_id": "unknown", "session_id": "session-u"],
            ["sheet": "grant", "project_id": "proj-alpha", "machine_id": "machine-1"],
            ["sheet": "grant", "project_id": "proj-alpha", "machine_id": "machine-1", "session_id": "session-u"],
            ["sheet": "grant", "project_id": "proj-alpha", "machine_id": "machine-1", "session_id": ""],
            ["sheet": "rename", "project_id": "proj-alpha"],
            ["sheet": "rename", "project_id": "proj-beta", "machine_id": "machine-1", "session_id": "session-1"],
            ["sheet": "rename", "project_id": "proj-alpha", "machine_id": "forged", "session_id": "session-1"],
            ["sheet": "revoke", "project_id": "proj-alpha", "machine_id": "machine-1", "session_id": "session-1", "task_id": "task-7"],
        ] {
            do { _ = try await PeopleHarness.ask("native_sheet", fields, on: surface, scope: scope); XCTFail("\(fields)") } catch {}
        }
    }

    func testNativeButtonExpiresOnASelectionChangeWithinOneComputer() async throws {
        let (surface, desk, scope) = try await preparedSurface()
        let source = ScriptedPeopleSource()
        let (reads, _) = PeopleHarness.reads(for: surface, source: source)
        let sibling = #"{"id":"other","project_id":"proj-alpha","machine_id":"machine-1","label":"Other","provider":"codex","lifecycle":"active","role":"worker","observation":"observed"}"#
        let roster = PeopleHarness.rosterJSON()
            .replacingOccurrences(of: #""session_count":"1""#, with: #""session_count":"2""#)
            .replacingOccurrences(of: #"{"id":"session-1""#, with: sibling + #",{"id":"session-1""#)
        await source.setJSON(roster)
        _ = try await reads.read("/v1/agents/roster?view=work", validator: "")
        let path = "/v1/agents/other/received?project_id=\(alphaSel)"
        let other = try PageAddress(path, route: NativeProjection.route(path, in: surface.routes))
        let fields = ["sheet": "grant", "project_id": "proj-alpha", "machine_id": "machine-1", "session_id": "session-1"]
        var switched = false
        desk.beforeRevalidate = { switched = surface.accepts(other) }
        do { _ = try await PeopleHarness.ask("native_sheet", fields, on: surface, scope: scope); XCTFail() }
        catch is PageRefusal {}
        XCTAssertTrue(switched)
        XCTAssertTrue(desk.openedComputers.isEmpty)
        desk.beforeRevalidate = {}
        await source.setJSON(PeopleHarness.receivedJSON(session: "other"))
        _ = try await reads.read(path, validator: "")
        var selected = fields
        selected["session_id"] = "other"
        _ = try await PeopleHarness.ask("native_sheet", selected, on: surface, scope: scope)
        XCTAssertEqual(desk.openedComputers.map(\.session), [PageID("other")])
    }

    func testNavigationFreshRevalidationMidFlightRevocationAndOffers() async throws {
        let (surface, desk, scope) = try await preparedSurface()
        _ = try await PeopleHarness.ask("open_project", ["project_id": "proj-alpha"], on: surface, scope: scope)
        _ = try await PeopleHarness.ask("open_ticket", ["project_id": "proj-alpha", "task_id": "task-7"], on: surface, scope: scope)
        _ = try await PeopleHarness.ask("open_triage", ["project_id": "proj-alpha", "triage_id": "triage-1"], on: surface, scope: scope)
        _ = try await PeopleHarness.ask("open_work", ["project_id": "proj-alpha", "session_id": "session-1"], on: surface, scope: scope)
        XCTAssertEqual(desk.openedProjects, [PageID("proj-alpha")])
        XCTAssertEqual(desk.openedTickets.count, 1)
        XCTAssertEqual(desk.openedTriages.count, 1)
        XCTAssertEqual(desk.openedWork.count, 1)

        // Forged ticket, triage, work, and foreign project refuse.
        for (kind, fields) in [
            ("open_ticket", ["project_id": "proj-alpha", "task_id": "forged"]),
            ("open_triage", ["project_id": "proj-alpha", "triage_id": "forged"]),
            ("open_work", ["project_id": "proj-alpha", "session_id": "forged"]),
            ("open_project", ["project_id": "proj-foreign"]),
        ] {
            do { _ = try await PeopleHarness.ask(kind, fields, on: surface, scope: scope); XCTFail(kind) } catch {}
        }

        // Fresh host revalidation refusal blocks handoff.
        desk.failRevalidation = true
        do { _ = try await PeopleHarness.ask("open_ticket", ["project_id": "proj-alpha", "task_id": "task-7"], on: surface, scope: scope); XCTFail("Stale host") } catch {}
        XCTAssertEqual(desk.openedTickets.count, 1)
        desk.failRevalidation = false

        // VoiceOver offer ignores forged requests and re-checks scope on activation.
        surface.offer(PageRequest(kind: "open_ticket", fields: ["project_id": "proj-alpha", "task_id": "forged"], view: UUID(), number: 1))
        surface.offer(PageRequest(kind: "open_triage", fields: ["project_id": "proj-alpha", "triage_id": "triage-1"], view: UUID(), number: 2))
        XCTAssertEqual(desk.offers.map(\.0), ["Open Triage"])

        // Mid-flight revocation during host revalidation aborts handoff.
        desk.beforeRevalidate = { surface.scope(to: [PeopleHarness.beta]) }
        do {
            _ = try await PeopleHarness.ask(
                "native_sheet",
                ["sheet": "revoke", "project_id": "proj-alpha", "machine_id": "machine-1", "session_id": "session-1"],
                on: surface, scope: scope
            )
            XCTFail("Revoked mid-flight")
        } catch {}
        XCTAssertTrue(desk.openedComputers.isEmpty)
        desk.beforeRevalidate = {}
        desk.offers.first?.1()
        await Task.yield()
        await Task.yield()
        XCTAssertEqual(desk.openedTriages.count, 1, "Revoked offer must not fire")
    }

    func testReopenedTicketRestoresComposer() async throws {
        let desk = SpyPeopleDesk(), source = ScriptedPeopleSource()
        let (surface, scope) = try await load(desk, from: source)
        do {
            _ = try await PeopleHarness.ask(
                "native_sheet",
                ["sheet": "send_note", "project_id": "proj-alpha", "session_id": "session-1", "task_id": "task-9"],
                on: surface, scope: scope
            )
            XCTFail("Closed ticket must refuse")
        } catch {}

        let reopened = PeopleHarness.receivedJSON().replacingOccurrences(of: #""status_category":"done""#, with: #""status_category":"active""#)
        let (reads, _) = PeopleHarness.reads(for: surface, source: source)
        await source.setJSON(reopened)
        _ = try await reads.read("/v1/agents/session-1/received?project_id=\(alphaSel)&limit=50", validator: "")
        _ = try await PeopleHarness.ask(
            "native_sheet",
            ["sheet": "send_note", "project_id": "proj-alpha", "session_id": "session-1", "task_id": "task-9"],
            on: surface, scope: scope
        )
        XCTAssertEqual(desk.openedComposers.map(\.ticket), [PageID("task-9")])
    }

    func testLegacyDeskCannotDropTicketOrBypassValidation() async throws {
        let desk = BaselineBridgeDesk(), source = ScriptedPeopleSource()
        let (surface, scope) = try await load(desk, from: source)
        for fields in [
            ["sheet": "send_note", "project_id": "proj-alpha", "session_id": "session-1", "task_id": "task-8"],
            ["sheet": "grant", "project_id": "proj-alpha", "machine_id": "machine-1", "session_id": "session-1"],
        ] {
            do { _ = try await PeopleHarness.ask("native_sheet", fields, on: surface, scope: scope); XCTFail() } catch is PageRefusal {}
        }
        XCTAssertTrue(desk.sheetsOpened.isEmpty)
    }

    func testExactReceivedGroupAndFreshValidation() async throws {
        let (surface, desk, scope) = try await preparedSurface()
        let source = ScriptedPeopleSource()
        let (reads, _) = PeopleHarness.reads(for: surface, source: source)
        let fields = ["sheet": "send_note", "project_id": "proj-alpha", "session_id": "session-1", "task_id": "task-8"]
        let roster = PeopleHarness.rosterJSON().replacingOccurrences(of: "ended", with: "active")
        await source.setJSON(roster)
        _ = try await reads.read("/v1/agents/roster?view=work", validator: "")
        let crossed = fields.merging(["session_id": "session-u"]) { $1 }
        do { _ = try await PeopleHarness.ask("native_sheet", crossed, on: surface, scope: scope); XCTFail() } catch is PageRefusal {}
        XCTAssertTrue(desk.checkedNotes.isEmpty)
        desk.failRevalidation = true
        do { _ = try await PeopleHarness.ask("native_sheet", fields, on: surface, scope: scope); XCTFail() } catch is PageRefusal {}
        XCTAssertEqual(desk.checkedNotes.first?.ticket, PageID("task-8"))
        desk.failRevalidation = false
        await source.setJSON(PeopleHarness.receivedJSON().replacingOccurrences(of: "active", with: "canceled"))
        _ = try await reads.read("/v1/agents/session-1/received?project_id=\(alphaSel)", validator: "")
        do { _ = try await PeopleHarness.ask("native_sheet", fields, on: surface, scope: scope); XCTFail() } catch is PageRefusal {}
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
