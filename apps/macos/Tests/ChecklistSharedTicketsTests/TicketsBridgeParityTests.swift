import ChecklistSharedTickets
import ChecklistTicketIntents
import Foundation
import os
import XCTest
@testable import ChecklistSharedWeb
@testable import ChecklistTransport

@MainActor
private final class ParityDummyReader: PageReader {
    func read(_ address: PageAddress) async throws -> PageValue { throw PageRefusal() }
    func bytes(of file: PageFile) async throws -> PageFileHandle { throw PageRefusal() }
}

@MainActor
private final class ParitySink: TicketIntentSink {
    var isPresentingControl = false
    var intents: [TicketIntent] = []

    func receive(_ intent: TicketIntent) -> Bool {
        intents.append(intent)
        return true
    }
}

@MainActor
private final class ParityWindow: TicketWindow {
    var query = TicketQuery()
    var opened: [OpenedRecord] = []

    func remember(_ query: TicketQuery, opened: [OpenedRecord]) {
        self.query = query
        self.opened = opened
    }

    func savedViews(for project: TicketID?) -> [SavedViewSummary] {
        [SavedViewSummary(id: TicketID("v1"), name: "Queue", isActive: true)]
    }
}

@MainActor
final class TicketsBridgeParityTests: XCTestCase {
    private let projects = [PageProject(id: "p", name: "First"), PageProject(id: "proj-demo", name: "Demo")]
    private let sha = String(repeating: "a", count: 64)

    private func makeSurface(
        tab: String = "tickets",
        projectID: String? = "p"
    ) -> (TicketsSurface, ParitySink, ParityWindow) {
        let sink = ParitySink()
        let window = ParityWindow()
        let surface = TicketsSurface(
            ParityDummyReader(),
            projects: projects,
            start: TicketsSurfaceStart(tab: tab, projectID: projectID),
            sink: sink,
            window: window
        )
        return (surface, sink, window)
    }

    /// F-1 regression: `DesktopProjection` must accept `ReviewRequirements` fields unconditionally and every
    /// recorded reply under `server/crates/checklist-web-core/tests/ticket-replies/` (all 24 files).
    func testAll24ExampleRepliesProjectThroughDesktopProjectionWithoutDenied() throws {
        let (surface, _, _) = makeSurface(projectID: "proj-demo")
        // An unlisted name is left out without an error, so the test listens for it.
        let leftOut = OSAllocatedUnfairLock(initialState: [String]())
        var projection = DesktopProjection(fields: surface.replyFields, cursorNames: surface.cursorNames) { name in
            leftOut.withLock { $0.append(name) }
        }
        let owners: Set<OpaqueID> = [OpaqueID("proj-demo"), OpaqueID("p")]
        let query = ProjectionQuery(
            ["v1", "projects", "proj-demo", "tickets", "task-1"],
            arguments: [],
            projectID: "proj-demo",
            scopeGeneration: "1"
        )

        // Unconditional check (runs even inside Mac-only deploy archives without server/ fixtures).
        let inlineDetail = Data(
            #"{"data":{"schema_version":1,"item":{"summary":{"id":"task-1","project_id":"proj-demo","key":"CL-1","revision":"5"},"requirements":{"checks":["unit"],"reject_bar":"blocking","required_evidence":["report"],"policy_revision":"9"}}}}"#
                .utf8
        )
        let projected = try projection.project(inlineDetail, query: query, owners: owners, epoch: 1)
        XCTAssertEqual(projected["item"]["requirements"]["reject_bar"].string, "blocking")
        XCTAssertEqual(projected["item"]["requirements"]["policy_revision"].string, "9")
        XCTAssertEqual(leftOut.withLock { $0 }, [])

        // Full 24-fixture sweep against server/crates/checklist-web-core/tests/ticket-replies/.
        let repoRoot = URL(filePath: #filePath)
            .deletingLastPathComponent() // ChecklistSharedTicketsTests
            .deletingLastPathComponent() // Tests
            .deletingLastPathComponent() // apps/macos
            .deletingLastPathComponent() // apps
            .deletingLastPathComponent() // repo root
        let repliesDir = repoRoot.appending(path: "server/crates/checklist-web-core/tests/ticket-replies")
        guard FileManager.default.fileExists(atPath: repliesDir.path) else {
            throw XCTSkip("server/crates/checklist-web-core/tests/ticket-replies not present in Mac-only archive")
        }
        let files = try FileManager.default.contentsOfDirectory(at: repliesDir, includingPropertiesForKeys: nil)
            .filter { $0.pathExtension == "json" }
            .sorted { $0.lastPathComponent < $1.lastPathComponent }
        XCTAssertEqual(files.count, 24, "Expected all 24 canonical ticket-replies example JSON files")
        for file in files {
            let data = try Data(contentsOf: file)
            _ = try projection.project(data, query: query, owners: owners, epoch: 1)
            XCTAssertEqual(leftOut.withLock { $0 }, [], file.lastPathComponent)
        }
    }

    /// F-2 & F-6 regression: every JS-emitted intent payload and place note in `Tests/Shared/ticket-bridge-parity.json`
    /// must pass `DesktopRequest` + `TicketsSurface` + `TicketsIntentBuilder`, and `keptNote` must match JS verbatim.
    func testJSEmittedIntentPayloadsAndPlaceNoteRoundTripThroughTicketsSurface() async throws {
        let (allSurface, _, _) = makeSurface(tab: "tickets", projectID: nil)
        XCTAssertEqual(allSurface.start, ["surface": "all", "tab": "tickets"])
        XCTAssertTrue(allSurface.capabilities.contains("place"))

        let (surface, sink, window) = makeSurface(tab: "tickets", projectID: "p")
        XCTAssertEqual(surface.start, ["project": "p", "tab": "tickets"])
        try seedDisplayedRecords(on: surface)
        let handles = try await fetchHandles(on: surface)

        let fixtureURL = URL(filePath: #filePath)
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .appending(path: "Shared/ticket-bridge-parity.json")
        let raw = try XCTUnwrap(JSONSerialization.jsonObject(with: try Data(contentsOf: fixtureURL)) as? [String: Any])
        let intents = try XCTUnwrap(raw["intents"] as? [[String: Any]])
        XCTAssertGreaterThanOrEqual(intents.count, 30)
        try await runParityIntents(intents, handles: handles, surface: surface, sink: sink, window: window)

        let placeObj = try XCTUnwrap(raw["place"] as? [String: Any])
        let canonical = try XCTUnwrap(placeObj["canonical"] as? String)
        let jsValue = try JSONDecoder().decode(WatchValue.self, from: Data(canonical.utf8))
        XCTAssertEqual(try XCTUnwrap(surface.kept(of: PageValue(jsValue))), canonical)
        let wrongKind = try JSONDecoder().decode(WatchValue.self, from: Data(#"{"kind":"media","project":"p"}"#.utf8))
        XCTAssertNil(surface.kept(of: PageValue(wrongKind)))
    }

    private func runParityIntents(
        _ intents: [[String: Any]],
        handles: (file: String, link: String),
        surface: TicketsSurface,
        sink: ParitySink,
        window: ParityWindow
    ) async throws {
        var seq = 0
        for item in intents {
            seq += 1
            let name = try XCTUnwrap(item["name"] as? String)
            let kind = try XCTUnwrap(item["kind"] as? String)
            let wire = try XCTUnwrap(item["wire"] as? [String: String])
            let fields = wire.mapValues { $0 == "$FILE_HANDLE" ? handles.file : ($0 == "$LINK_HANDLE" ? handles.link : $0) }
            let body = fields.merging(["view": "v", "version": "1", "number": "\(seq)", "operation": kind]) { $1 }
            let desktopReq = try DesktopRequest(body, view: "v", after: seq - 1, rules: surface.requests)
            let req = PageRequest(kind: desktopReq.kind, fields: desktopReq.fields, view: UUID(), number: desktopReq.number)
            if try surface.received(req) == nil { _ = try await surface.perform(req) }
            assertParityIntentOutcome(name: name, sink: sink, window: window)
        }
    }

    private func assertParityIntentOutcome(name: String, sink: ParitySink, window: ParityWindow) {
        if name == "ticket_change_with_float_anchor" {
            guard case .ticketChange(let change) = sink.intents.last else { return XCTFail("Expected ticketChange for \(name)") }
            XCTAssertEqual(change.anchor, TicketAnchor(x: 11, y: 20, width: 81, height: 30))
        }
        if name == "view_source_state" {
            XCTAssertEqual(window.query.sourceProvider, TicketID("github"))
            XCTAssertEqual(window.query.externalState, TicketID("update_failed"))
        }
        if name == "view_source_none" {
            XCTAssertEqual(window.query.sourceProvider, TicketID("none"))
            XCTAssertNil(window.query.externalState)
        }
        if name == "view_single_open_and_project" {
            XCTAssertEqual(window.query.project, TicketID("p"))
            XCTAssertEqual(window.query.status, TicketID("blocked"))
            XCTAssertEqual(window.opened, [OpenedRecord(project: TicketID("p"), id: TicketID("t1"), kind: .ticket)])
        }
    }

    private func seedDisplayedRecords(on surface: TicketsSurface) throws {
        let payloads: [(String, String)] = [
            ("/v1/projects/p1_70/tickets/t1",
             #"{"item":{"summary":{"id":"t1","project_id":"p","key":"CL-1","revision":"5"},"brief":"See https://example.com/a","acceptance":[]}}"#),
            ("/v1/projects/p1_70/tickets/t1/attachments?more=1",
             #"{"project_id":"p","parent_id":"t1","rows":[{"id":"f1","project_id":"p","task_id":"t1","revision":"2","version":"1","sha256":"\#(sha)"}]}"#),
            ("/v1/projects/p1_70/epics", #"{"rows":[{"id":"e1","project_id":"p","revision":"1"}]}"#),
            ("/v1/projects/p1_70/triages", #"{"rows":[{"id":"g1","project_id":"p","revision":"2"}]}"#),
            ("/v1/projects/p1_70/tickets/t1/requests", #"{"project_id":"p","parent_id":"t1","rows":[{"id":"req1","project_id":"p"}]}"#),
            ("/v1/projects/p1_70/tickets/t1/review",
             #"{"project_id":"p","parent_id":"t1","rows":[{"id":"find1","project_id":"p","task_id":"t1","kind":"finding","request_id":"rr1"}]}"#),
            ("/v1/projects/p1_70/messages/m1",
             #"{"item":{"id":"m1","project_id":"p","parent":"ticket","parent_id":"t1","text":"hi","revisions":[],"files":[]}}"#),
        ]
        for (path, json) in payloads {
            let route = try NativeProjection.route(path, in: surface.routes)
            try surface.delivered(PageValue(try JSONDecoder().decode(WatchValue.self, from: Data(json.utf8))),
                                  for: PageAddress(path, route: route))
        }
    }

    private func fetchHandles(on surface: TicketsSurface) async throws -> (file: String, link: String) {
        let req = PageRequest(kind: "handles", fields: ["project_id": "p", "task_id": "t1"], view: UUID(), number: 999)
        let reply = try await surface.perform(req)
        let parsed = try JSONSerialization.jsonObject(with: Data(try XCTUnwrap(reply["handles"]).utf8)) as? [String: [[String: String]]]
        return (try XCTUnwrap(parsed?["files"]?.first?["handle"]), try XCTUnwrap(parsed?["links"]?.first?["handle"]))
    }
}
