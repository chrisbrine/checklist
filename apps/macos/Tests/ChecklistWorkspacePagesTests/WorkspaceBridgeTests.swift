import ChecklistOverview
@testable import ChecklistSharedWeb
@testable import ChecklistTestFixtures
import ChecklistTransport
@testable import ChecklistWatchCore
@testable import ChecklistWorkspacePages
@testable import ChecklistWorkspacePeople
import ChecklistWorkspaceSummary
import Foundation
import XCTest

@MainActor
final class WorkspaceBridgeTests: XCTestCase {
    private let project = PageProject(id: "p", name: "Example")
    private let selected = PageID("p")
    private let session = PageID("sender")

    private func watcher(_ client: ChecklistClient) throws -> WatchModel {
        let watcher = WatchModel()
        watcher.client = client
        watcher.status = .current
        watcher.projects = .loaded([try workspaceRow()])
        watcher.selectedProject = WatchID("p", "p")
        return watcher
    }

    func testNativeOfferExpiresAndOnlyTheDisplayedButtonCanResolveIt() throws {
        let offers = WorkspaceOffers()
        var results: [Bool] = []
        offers.show("Expired", for: .zero) { results.append($0) }
        let expired = try XCTUnwrap(offers.pending)
        offers.resolve(expired.id, confirmed: true)
        offers.show("Old") { results.append($0) }
        let old = try XCTUnwrap(offers.pending)
        offers.show("Current") { results.append($0) }
        let current = try XCTUnwrap(offers.pending)
        offers.resolve(old.id, confirmed: true)
        XCTAssertEqual(results, [false, false])
        offers.resolve(current.id, confirmed: true)
        offers.resolve(current.id, confirmed: true)
        XCTAssertNil(offers.pending)
        XCTAssertEqual(results, [false, false, true])
    }

    func testClearRequiresLiveAccessAndTheSameGrantThroughConfirmation() async throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        try await fixture.withSession { _ in
            let model = try watcher(fixture.client)
            let bridge = WorkspaceDeskBridge(handlers: .init(), watcher: model)
            let desk: any OverviewDesk = bridge
            let offers = WorkspaceOffers()
            bridge.offers = offers
            var decisions: [Bool] = []
            desk.keep([selected])
            desk.offerClear { decisions.append($0) }
            let first = try XCTUnwrap(offers.pending)
            XCTAssertEqual(first.title, "Clear completed tickets")
            offers.resolve(first.id, confirmed: true)
            desk.offerClear { decisions.append($0) }
            model.projects = .loaded([try workspaceRow(grant: "2")])
            offers.resolve(try XCTUnwrap(offers.pending).id, confirmed: true)
            desk.offerClear { decisions.append($0) }
            desk.reread()
            desk.offerClear { decisions.append($0) }
            desk.keep([])
            desk.keep([selected])
            model.status = .stale
            desk.offerClear { decisions.append($0) }
            XCTAssertNil(offers.pending)
            XCTAssertEqual(decisions, [true, false, false, false, false])
        }
    }

    func testOverviewUsesNativePreferenceOnReopenForAllAndExactProject() async throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        try await fixture.withSession { scope in
            let model = try watcher(fixture.client)
            let bridge = WorkspaceDeskBridge(handlers: .init(), watcher: model)
            let expected = try OverviewDigest.key(scope: scope, project: "p")
            let all = try OverviewDigest.key(scope: scope, project: nil)
            XCTAssertNotEqual(expected, all)
            let saved = [expected, all].map { ($0, UserDefaults.standard.object(forKey: $0)) }
            defer { for (key, prior) in saved { UserDefaults.standard.set(prior, forKey: key) } }
            let now = Date.now
            UserDefaults.standard.set(now.addingTimeInterval(-800), forKey: expected)
            UserDefaults.standard.set(now.addingTimeInterval(-400), forKey: all)
            try await readDigest(bridge, projectID: nil, expected: all)
            try await readDigest(bridge, projectID: "p", expected: expected)
            let otherWindow = WorkspaceDeskBridge(handlers: .init(), watcher: model)
            UserDefaults.standard.set(now.addingTimeInterval(-60), forKey: expected)
            try await readDigest(otherWindow, projectID: "p", expected: expected)
            model.status = .stale
            do {
                _ = try await bridge.digestKey(project: selected)
                XCTFail("A disconnected window cannot change the cutoff")
            } catch is PageRefusal {}
        }
    }

    private func readDigest(_ bridge: WorkspaceDeskBridge, projectID: String?, expected: String) async throws {
        let surface = OverviewSurface(projects: [project], desk: bridge)
        await surface.prepare()
        let desk: any OverviewDesk = bridge
        let current = try await desk.digestKey(project: projectID.map(PageID.init))
        XCTAssertEqual(current, expected)
        let fields = projectID.map { ["project_id": $0] } ?? [:]
        let visit = try await surface.perform(.init(kind: "begin_digest", fields: fields, view: UUID(), number: 1))
        let date = try XCTUnwrap(UserDefaults.standard.object(forKey: expected) as? Date)
        XCTAssertEqual(visit["first"], "false")
        XCTAssertEqual(visit["since"], date.formatted(Date.ISO8601FormatStyle(includingFractionalSeconds: true)))
        surface.end()
    }

    func testOverviewListPreservesSearchAndScopeAndSettingsRevalidatesTheProject() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == "/v1/projects" else { return false }
            OwnerFixture.respond(reply, data: ["projects": [["id": "p", "name": "Example", "revision": 3]]])
            return true
        }
        try await fixture.withSession { _ in
            var sent: [[String?]] = [], settings: [String] = []
            var handlers = WorkspaceDeskBridge.Handlers()
            handlers.openInbox = { sent.append([$0, $1, $2, $3]) }
            handlers.openSettings = { settings.append($0) }
            let model = try watcher(fixture.client)
            let bridge = WorkspaceDeskBridge(handlers: handlers, watcher: model)
            let surface = OverviewSurface(projects: [project], desk: bridge)
            await surface.prepare()
            let path = "/v1/workspace/overview/summary?limit=25&project_id=\(project.selector)&text=Need%20help"
            let address = try PageAddress(path, route: NativeProjection.route(path, in: surface.routes))
            XCTAssertTrue(surface.accepts(address))
            let data = try wire(["schema_version": 1, "tickets_page": ["tickets_available": true, "requests_available": true,
                "matched_count": "0", "tasks": [], "has_more": false, "overview_request_count": "0", "overview_requests": []] as [String: Any]])
            try surface.delivered(PageValue(data), for: address)
            let fields = ["project_id": "p", "query": "Need help"]
            _ = try await surface.perform(.init(kind: "open_inbox", fields: fields, view: UUID(), number: 1))
            let info: any ProjectInfoDesk = bridge
            let valid = await info.validateSettings(project: selected)
            XCTAssertTrue(valid)
            info.openSettings(project: selected)
            model.projects = .loaded([])
            let removed = await info.validateSettings(project: selected)
            XCTAssertFalse(removed)
            info.openSettings(project: selected)
            bridge.openInbox(project: PageID("other"), kind: nil, id: nil, query: "Need help")
            XCTAssertEqual(sent, [["p", nil, nil, "Need help"]])
            XCTAssertEqual(settings, ["p"])
        }
    }

    func testOnlyTheCurrentRequestAndKindMayOpen() throws {
        let id = PageID("r")
        let row = try wire(["id": "r", "project_id": "p", "kind": "request", "status": "open"])
        XCTAssertTrue(WorkspaceDeskBridge.matches(row, project: selected, kind: "request", id: id))
        XCTAssertFalse(WorkspaceDeskBridge.matches(row, project: PageID("q"), kind: "request", id: id))
        XCTAssertFalse(WorkspaceDeskBridge.matches(row, project: selected, kind: "media", id: id))
        let closed = try wire(["id": "r", "project_id": "p", "kind": "request", "status": "answered"])
        XCTAssertFalse(WorkspaceDeskBridge.matches(closed, project: selected, kind: "request", id: id))
    }

    private func people() throws -> OwnerFixture {
        try OwnerFixture { request, reply, _ in
            switch request.path {
            case "/v1/agents/sender/overview":
                OwnerFixture.respond(reply, data: ["session_id": "sender", "label": "Sender", "provider": "codex",
                    "state": "active", "work": [], "projects": [["project_id": "p", "project_name": "Example"]],
                    "computer": ["computer_id": "e0168cbc-a427-4c0d-9604-f84fab51de22", "name": "Studio", "name_source": "reported"],
                    "received": ["items": [], "next": NSNull()] as [String: Any]])
            case "/v1/projects/p/tickets/t":
                OwnerFixture.respond(reply, data: ["id": "t", "project_id": "p", "status_category": "active"])
            default: return false
            }
            return true
        }
    }

    private func connected(_ model: WatchModel, reads: (any LegacyAgentReads)? = nil,
                           show: @escaping @MainActor (WorkspaceAgentSheet) -> Void) -> any PeopleDesk {
        var handlers = WorkspaceDeskBridge.Handlers()
        handlers.openAgent = show
        let desk = WorkspaceDeskBridge(handlers: handlers, watcher: model, reads: reads)
        desk.keep([selected])
        return desk
    }

    func testNoteIsOneUseAndPinnedToTheCurrentProjectSessionAndReceivedTicket() async throws {
        let fixture = try people()
        try await fixture.withSession { _ in
            let model = try watcher(fixture.client)
            var sheets: [WorkspaceAgentSheet] = []
            let desk = connected(model) { sheets.append($0) }
            let offered = await desk.sheets()
            XCTAssertEqual(offered, ["send_note"])
            let target = PeopleNoteTarget(project: selected, session: session, ticket: PageID("t"), sessionLabel: "Sender")
            try await desk.revalidateNote(target)
            XCTAssertThrowsError(try desk.openComposer(.init(project: selected, session: session, ticket: nil, sessionLabel: "Sender")))
            XCTAssertThrowsError(try desk.openComposer(target))
            try await desk.revalidateNote(target)
            try desk.openComposer(target)
            XCTAssertThrowsError(try desk.openComposer(target))
            let sheet = try XCTUnwrap(sheets.first)
            guard case .note(let recipient, let ticket, _) = sheet.destination else { return XCTFail("Expected a composer") }
            XCTAssertEqual(ticket, WatchID("p", "t"))
            XCTAssertEqual(recipient.id, "sender")
            XCTAssertNotNil(sheet.current)
            model.projects = .loaded([try workspaceRow(grant: "2")])
            XCTAssertNil(sheet.current)
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
        }
    }

    func testArchivedSessionRefusesNotesAndComputerActionsBeforeLookup() async throws {
        let fixture = try people()
        try await fixture.withSession { _ in
            let model = try watcher(fixture.client)
            model.projects = .loaded([try workspaceRow(archived: true), try workspaceRow(id: "other")])
            let desk = connected(model, reads: WorkspaceReads(client: fixture.client)) { _ in XCTFail("Unexpected sheet") }
            do {
                try await desk.revalidateNote(.init(project: selected, session: session, ticket: nil, sessionLabel: "Sender"))
                XCTFail("Archived composer")
            } catch is PageRefusal {}
            for action in [PeopleComputerAction.grant, .rename, .revoke] {
                let target = PeopleComputerTarget(action: action, project: selected, machine: studioSelector,
                                                  session: session, label: "Studio", nameSource: .reported)
                do {
                    try await desk.revalidateComputer(target)
                    XCTFail("Archived computer")
                } catch is PageRefusal {}
            }
            XCTAssertTrue(fixture.requests("/v1/agents/sender/overview").isEmpty)
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
        }
    }

    func testComputerActionsPinIssuerAndRenameUsesPhysicalIDWithoutSending() async throws {
        let fixture = try people()
        try await fixture.withSession { _ in
            var sheets: [WorkspaceAgentSheet] = []
            let reads = WorkspaceReads(client: fixture.client)
            let desk = connected(try watcher(fixture.client), reads: reads) { sheets.append($0) }
            let allowed = await desk.sheets()
            XCTAssertEqual(allowed, ["send_note", "grant", "rename", "revoke"])
            for action in [PeopleComputerAction.grant, .rename, .revoke] {
                let target = PeopleComputerTarget(action: action, project: selected, machine: studioSelector,
                                                  session: session, label: "Studio", nameSource: .reported)
                try await desk.revalidateComputer(target)
                try desk.openComputerControl(target)
                XCTAssertThrowsError(try desk.openComputerControl(target))
            }
            XCTAssertEqual(sheets.count, 3)
            for sheet in [sheets[0], sheets[2]] {
                guard case .computer(let control) = sheet.destination else { return XCTFail("Expected a computer") }
                XCTAssertEqual(control.expectedIssuer, "issuer")
                let verified = try await control.confirm()
                XCTAssertEqual(verified.identity, "issuer")
            }
            guard case .rename(let rename) = sheets[1].destination else { return XCTFail("Expected a rename") }
            XCTAssertEqual(try rename.command("New label").identity, "e0168cbc-a427-4c0d-9604-f84fab51de22")
            XCTAssertThrowsError(try rename.command(" "))
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
        }
    }
}

private let studioSelector = PageID("8487cb53ec57fdcebfe707bcfd27b3b904360d4d981e5702713b776a1d489a7f")

@MainActor
final class ComputerSelectorTests: XCTestCase {
    func testSameNameCannotSubstituteAnotherHostOrALegacyEnrollment() throws {
        let project = PageID("p"), session = PageID("sender")
        let target = PeopleComputerTarget(action: .grant, project: project, machine: studioSelector, session: session,
                                          label: "Studio", nameSource: .verified)
        let changed = try AgentRosterComputer(wire(["computer_id": "e0168cbc-a427-4c0d-9604-f84fab51de23",
                                                     "name": "Studio", "name_source": "reported"]), project: nil)
        let derived = try AgentRosterComputer(wire(["computer_id": "legacy:attested", "name": "Studio",
                                                     "name_source": "derived"]), project: nil)
        XCTAssertFalse(target.matches(changed, issuer: "issuer"))
        XCTAssertFalse(target.matches(derived, issuer: "issuer"))
        let selector = PageID("0a91a506d5c18c20fcee0986cf4b9d227f047ff77ce7e0dda3d2e3b2ef76627f")
        let legacy = PeopleComputerTarget(action: .revoke, project: project, machine: selector, session: session,
                                          label: "Studio", nameSource: .verified)
        XCTAssertTrue(legacy.matches(derived, issuer: "issuer"))
        XCTAssertFalse(legacy.matches(derived, issuer: "sibling"))
    }
}

func workspaceRow(id: String = "p", grant: String = "1", archived: Bool = false) throws -> WatchRow {
    try XCTUnwrap(WatchRow(wire(["id": id, "project_id": id, "revision": 3, "name": "Example",
                                "grant_generation": grant, "archived": archived])))
}

private struct WorkspaceReads: LegacyAgentReads {
    let client: ChecklistClient
    var windowID: UUID? { nil }
    func computers(project: String?, cursor: String?, generation: String?) async throws -> AgentPage<AgentComputer> {
        let computers = try ["sibling", "issuer"].map { try AgentComputer(wire(["machine_id": $0, "label": "Studio"])) }
        return AgentPage(rows: computers)
    }

    func sessions(machine: String, project: String?, includeEnded: Bool, cursor: String?,
                  generation: String?) async throws -> AgentPage<AgentSession> {
        guard ["issuer", "sibling"].contains(machine), project == "p" else { return AgentPage(rows: []) }
        let id = machine == "issuer" ? "sender" : "other"
        let session = try AgentSession(wire(["machine_id": machine, "label": "Sender", "session_id": id,
            "state": "current", "observation_state": "observed", "provider": "codex"]), machine: machine)
        return AgentPage(rows: [session])
    }
}
