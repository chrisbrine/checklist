import AppKit
import ChecklistSharedTickets
import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTrustedControls
import SwiftUI
import XCTest
@testable import ChecklistOwner
@testable import ChecklistSharedWeb
@testable import ChecklistTestFixtures
@testable import ChecklistTestViews
@testable import ChecklistTicketActions
@testable import ChecklistTransport

@MainActor
private final class DummyTicketReader: PageReader {
    func read(_ address: PageAddress) async throws -> PageValue { throw PageRefusal() }
    func bytes(of file: PageFile) async throws -> PageFileHandle { throw PageRefusal() }
}

@MainActor
private final class PassiveTicketWindow: TicketWindow {
    var query = TicketQuery()
    var opened: [OpenedRecord] = []
    func remember(_ query: TicketQuery, opened: [OpenedRecord]) { (self.query, self.opened) = (query, opened) }
    func savedViews(for project: TicketID?) -> [SavedViewSummary] { [] }
}

/// Provider hosting a real `TicketArchiveSheet` with the requested `FormEntry` so Check 4 exercises
/// the exact sheet `.task` lifecycle and proves `entry: .page` fires zero admissions/signatures.
@MainActor
private final class ArchiveCheckProvider: TicketFormProvider {
    let client: ChecklistClient
    let record: WatchValue
    let session: TicketActionSession
    let forcedEntry: CommitEntry?

    init(client: ChecklistClient, record: WatchValue, session: TicketActionSession, forcedEntry: CommitEntry? = nil) {
        self.client = client
        self.record = record
        self.session = session
        self.forcedEntry = forcedEntry
    }

    var forms: Set<TicketFormKind> { [.ticketForm] }

    func form(for intent: TicketIntent, entry: FormEntry, close: @escaping () -> Void) -> AnyView? {
        guard case .ticketForm(let request) = intent, request.form == .archive else { return nil }
        let id = WatchID(request.target.project.rawValue, request.target.id.rawValue)
        let target = TicketActionTarget(id: id, record: record)
        let context = TicketFormContext(client: client, target: target, connected: true,
                                        session: session, refresh: {})
        let effective: CommitEntry = forcedEntry ?? (entry == .page ? .page : .native)
        return AnyView(TicketArchiveSheet(context: context, entry: effective))
    }
}

/// Border Check 4: Hostile-page open test.
/// Sends every `TicketIntentKind.allCases`, waits, replays same/older numbers, reloads, and proves:
/// zero admissions, zero signatures, zero journal lines, zero pasteboard writes, and zero external opens.
/// Includes the planted-fault test giving `TicketArchiveSheet` its old auto-preview start.
@MainActor
final class HostileTicketPageTests: XCTestCase {
    private let project = PageProject(id: "p", name: "First")
    private let sha = String(repeating: "a", count: 64)

    func testEveryTicketIntentKindProducesZeroSignaturesAdmissionsJournalPasteboardOrOpens() async throws {
        let signatures = Record<Int>(), externalOpens = Record<String>()
        let fixture = try makeFixture(signatures: signatures)
        let ticket = try makeTicketRecord()
        var actions = TicketRouterActions()
        actions.copyText = { _ in externalOpens.add("pasteboard") }
        let pasteboardBefore = NSPasteboard.general.changeCount

        try await fixture.withSession { _ in
            let session = TicketActionSession()
            await session.observe(WatchID("p", "t1"), client: fixture.client, connected: true)
            let baseline = try await captureBaseline(fixture)
            let router = TicketIntentRouter(providers: [ArchiveCheckProvider(client: fixture.client, record: ticket, session: session)], actions: actions)
            let (surface, handles) = try await seedSurface(router: router)
            let lastNumber = try await exerciseAllKinds(on: surface, router: router, handles: handles)
            try await Task.sleep(for: .seconds(2))
            verifyStaleNumbersRefused(lastNumber: lastNumber, on: surface)
            try await verifyReloadedSurface(router: router, staleLinkHandle: handles.link)
            try await assertZeroSideEffects(fixture, baseline: baseline, signatures: signatures,
                                            pasteboardBefore: pasteboardBefore, externalOpens: externalOpens)
        }
    }

    /// Planted fault: giving `TicketArchiveSheet` its old native auto-preview start must fail the zero-signature check.
    func testPlantedFaultArchiveSheetAutoPreviewFailsZeroSignatureCheck() async throws {
        let signatures = Record<Int>()
        let fixture = try makeFixture(signatures: signatures)
        let ticket = try makeTicketRecord()

        try await fixture.withSession { _ in
            fixture.device.permit()
            let session = TicketActionSession()
            await session.observe(WatchID("p", "t1"), client: fixture.client, connected: true)
            let faultyProvider = ArchiveCheckProvider(client: fixture.client, record: ticket, session: session, forcedEntry: .native)
            let router = TicketIntentRouter(providers: [faultyProvider])
            let (surface, _) = try await seedSurface(router: router)
            try await send("ticket_form", fields: ["project_id": "p", "task_id": "t1", "revision": "5", "form": "archive"],
                           number: 1, on: surface)
            let form = try XCTUnwrap(router.activeForm)
            let hosted = HostedView(form.view, size: CGSize(width: 520, height: 380))
            defer { hosted.close() }
            let deadline = ContinuousClock.now + .seconds(3)
            while fixture.requests("/v1/command-admissions").isEmpty && signatures.values.isEmpty
                    && ContinuousClock.now < deadline {
                try await Task.sleep(for: .milliseconds(25))
            }
            let caught = !fixture.requests("/v1/command-admissions").isEmpty || !signatures.values.isEmpty
            XCTAssertTrue(caught, "Planted fault (auto-preview on appear) MUST trigger an admission/signature")
        }
    }

    private func captureBaseline(_ fixture: OwnerFixture) async throws -> (admissions: Int, commands: Int, journal: Int) {
        let admissions = fixture.requests("/v1/command-admissions").count
        let commands = fixture.server.requests.filter { $0.path.hasPrefix("/v1/commands/") }.count
        let journal = try await fixture.client.pendingCommandIDs().count
        return (admissions, commands, journal)
    }

    private func exerciseAllKinds(
        on surface: TicketsSurface, router: TicketIntentRouter, handles: (file: String, link: String)
    ) async throws -> Int {
        let payloads = makeAllKindPayloads(handles: handles)
        XCTAssertEqual(Set(payloads.keys), Set(TicketIntentKind.allCases), "Every TicketIntentKind must be exercised")
        var number = 0
        for kind in TicketIntentKind.allCases {
            number += 1
            try await send(kind.rawValue, fields: try XCTUnwrap(payloads[kind]), number: number, on: surface)
            try await hostActiveFormIfPresent(router: router, waitMs: 120)
            router.dismissRowMenu()
        }
        return number
    }

    private func verifyStaleNumbersRefused(lastNumber: Int, on surface: TicketsSurface) {
        for staleNumber in [lastNumber, max(1, lastNumber - 1)] {
            let body = ["view": "v", "version": "1", "number": "\(staleNumber)", "operation": "deselect"]
            XCTAssertThrowsError(try DesktopRequest(body, view: "v", after: lastNumber, rules: surface.requests))
        }
    }

    private func verifyReloadedSurface(router: TicketIntentRouter, staleLinkHandle: String) async throws {
        let (reloaded, _) = try await seedSurface(router: router)
        do {
            try await send("hand_out", fields: ["project_id": "p", "handle": staleLinkHandle], number: 1, on: reloaded)
            XCTFail("Old generation handle must be refused after reload")
        } catch {}
        try await send("ticket_form", fields: ["project_id": "p", "task_id": "t1", "revision": "5", "form": "archive"],
                       number: 2, on: reloaded)
        try await hostActiveFormIfPresent(router: router, waitMs: 250)
    }

    private func hostActiveFormIfPresent(router: TicketIntentRouter, waitMs: Int) async throws {
        guard let form = router.activeForm else { return }
        let hosted = HostedView(form.view, size: CGSize(width: 520, height: 380))
        try await Task.sleep(for: .milliseconds(waitMs))
        hosted.close()
        router.dismissForm()
    }

    private func assertZeroSideEffects(
        _ fixture: OwnerFixture, baseline: (admissions: Int, commands: Int, journal: Int),
        signatures: Record<Int>, pasteboardBefore: Int, externalOpens: Record<String>
    ) async throws {
        let admissions = fixture.requests("/v1/command-admissions").count - baseline.admissions
        let commands = fixture.server.requests.filter { $0.path.hasPrefix("/v1/commands/") }.count - baseline.commands
        let journal = try await fixture.client.pendingCommandIDs().count - baseline.journal
        XCTAssertEqual(admissions, 0, "Zero command admissions permitted")
        XCTAssertEqual(commands, 0, "Zero signed commands permitted")
        XCTAssertEqual(signatures.values.count, 0, "Zero owner signatures permitted")
        XCTAssertEqual(journal, 0, "Zero new journal entries permitted")
        XCTAssertEqual(NSPasteboard.general.changeCount, pasteboardBefore, "Zero pasteboard writes permitted")
        XCTAssertEqual(externalOpens.values, [], "Zero external opens or copies permitted")
    }

    private func makeFixture(signatures: Record<Int>) throws -> OwnerFixture {
        try OwnerFixture(onPresence: { signatures.add(1) }) { request, reply, service in
            if request.path == "/v1/projects/p/tickets/t1" {
                OwnerFixture.respond(reply, data: ["task": ["id": "t1", "project_id": "p", "revision": 5, "status_category": "queued"]])
                return true
            }
            if request.path.hasPrefix("/v1/commands/") {
                OwnerFixture.accept(request, using: service, reply, data: [
                    "eligible_bytes": 0, "retained_bytes": 0, "held_bytes": 0, "hold_reasons": [],
                ])
                return true
            }
            return false
        }
    }

    private func makeTicketRecord() throws -> WatchValue {
        try wire([
            "id": "t1", "project_id": "p", "key": "CL-1", "title": "Archive test",
            "revision": 5, "status_category": "queued", "archived": false, "trashed": false, "purged": false,
        ])
    }

    private func seedSurface(router: TicketIntentRouter) async throws -> (TicketsSurface, (file: String, link: String)) {
        let surface = TicketsSurface(
            DummyTicketReader(), projects: [project], start: TicketsSurfaceStart(tab: "tickets", projectID: "p"),
            sink: router, window: PassiveTicketWindow()
        )
        try deliver(
            #"{"item":{"summary":{"id":"t1","project_id":"p","key":"CL-1","revision":"5"},"brief":"See https://example.com/a","acceptance":[]}}"#,
            "/v1/projects/p1_70/tickets/t1", to: surface
        )
        try deliver(
            #"{"project_id":"p","parent_id":"t1","rows":[{"id":"f1","project_id":"p","task_id":"t1","revision":"2","version":"1","sha256":"\#(sha)"}]}"#,
            "/v1/projects/p1_70/tickets/t1/attachments?more=1", to: surface
        )
        try deliver(#"{"rows":[{"id":"e1","project_id":"p","revision":"1"}]}"#, "/v1/projects/p1_70/epics", to: surface)
        try deliver(#"{"rows":[{"id":"g1","project_id":"p","revision":"2"}]}"#, "/v1/projects/p1_70/triages", to: surface)
        try deliver(#"{"project_id":"p","parent_id":"t1","rows":[{"id":"req1","project_id":"p"}]}"#,
                    "/v1/projects/p1_70/tickets/t1/requests", to: surface)
        try deliver(#"{"project_id":"p","parent_id":"t1","rows":[{"id":"find1","project_id":"p","task_id":"t1","kind":"finding","request_id":"rr1"}]}"#,
                    "/v1/projects/p1_70/tickets/t1/review", to: surface)
        try deliver(#"{"item":{"id":"m1","project_id":"p","parent":"ticket","parent_id":"t1","text":"hi","revisions":[],"files":[]}}"#,
                    "/v1/projects/p1_70/messages/m1", to: surface)
        let req = PageRequest(kind: "handles", fields: ["project_id": "p", "task_id": "t1"], view: UUID(), number: 999)
        let reply = try await surface.perform(req)
        let parsed = try JSONSerialization.jsonObject(with: Data(try XCTUnwrap(reply["handles"]).utf8)) as? [String: [[String: String]]]
        return (surface, (try XCTUnwrap(parsed?["files"]?.first?["handle"]), try XCTUnwrap(parsed?["links"]?.first?["handle"])))
    }

    private func deliver(_ json: String, _ path: String, to surface: TicketsSurface) throws {
        let route = try NativeProjection.route(path, in: surface.routes)
        let value = try JSONDecoder().decode(WatchValue.self, from: Data(json.utf8))
        try surface.delivered(PageValue(value), for: PageAddress(path, route: route))
    }

    private func send(_ kind: String, fields: [String: String], number: Int, on surface: TicketsSurface) async throws {
        let body = fields.merging(["view": "v", "version": "1", "number": "\(number)", "operation": kind]) { $1 }
        _ = try DesktopRequest(body, view: "v", after: number - 1, rules: surface.requests)
        let request = PageRequest(kind: kind, fields: fields, view: UUID(), number: number)
        if try surface.received(request) == nil {
            _ = try await surface.perform(request)
        }
    }

    private func makeAllKindPayloads(handles: (file: String, link: String)) -> [TicketIntentKind: [String: String]] {
        let anchor = #"{"x":10,"y":20,"width":40,"height":24}"#
        return [
            .ticketSelection: ["project_id": "p", "task_id": "t1", "revision": "5"],
            .deselect: [:],
            .ticketChange: ["project_id": "p", "task_id": "t1", "revision": "5", "what": "status", "anchor": anchor],
            .ticketForm: ["project_id": "p", "task_id": "t1", "revision": "5", "form": "archive"],
            .newTicket: ["project_id": "p", "epic_id": "e1"],
            .note: ["project_id": "p", "task_id": "t1"],
            .noteCorrect: ["project_id": "p", "message_id": "m1"],
            .filesAdd: ["project_id": "p", "task_id": "t1"],
            .fileManage: ["project_id": "p", "task_id": "t1", "handle": handles.file],
            .fileLookup: ["project_id": "p", "task_id": "t1"],
            .sourceLookup: ["project_id": "p", "task_id": "t1"],
            .handOut: ["project_id": "p", "handle": handles.link],
            .rowMenu: ["project_id": "p", "task_id": "t1", "anchor": anchor],
            .copyText: ["project_id": "p", "task_id": "t1", "part": "source"],
            .groupForm: ["project_id": "p", "group": "epic", "group_id": "e1", "revision": "1", "form": "edit"],
            .bulkForm: ["project_id": "p", "change": "status", "task_ids": #"["t1"]"#],
            .workForm: ["project_id": "p", "task_id": "t1", "revision": "5", "form": "complete"],
            .reviewForm: ["project_id": "p", "task_id": "t1", "form": "waive", "target_id": "find1"],
            .handoffForm: ["project_id": "p", "task_id": "t1", "form": "codex"],
            .openRequest: ["project_id": "p", "request_id": "req1"],
            .openProject: ["project_id": "p"],
            .nativeSheet: ["project_id": "p", "sheet": "project_settings"],
            .nativePage: [:],
            .view: ["query": #"{"project":"p","surface":"current"}"#, "open": "[]"],
            .savedView: ["form": "remove", "project_id": "p", "id": "v1"],
        ]
    }
}
