import ChecklistSharedTickets
import ChecklistTicketIntents
import Foundation
import XCTest
@testable import ChecklistSharedWeb
@testable import ChecklistTransport

@MainActor
private final class DummyReader: PageReader {
    func read(_ address: PageAddress) async throws -> PageValue { throw PageRefusal() }
    func bytes(of file: PageFile) async throws -> PageFileHandle { throw PageRefusal() }
}

@MainActor
private final class RecordingTicketSink: TicketIntentSink {
    var isPresentingControl = false
    var intents: [TicketIntent] = []

    func receive(_ intent: TicketIntent) -> Bool {
        intents.append(intent)
        return true
    }
}

@MainActor
private final class RecordingTicketWindow: TicketWindow {
    var query = TicketQuery()
    var opened: [OpenedRecord] = []
    var views: [SavedViewSummary] = [
        SavedViewSummary(id: TicketID("v1"), name: "My Queue", isActive: true),
    ]

    func remember(_ query: TicketQuery, opened: [OpenedRecord]) {
        self.query = query
        self.opened = opened
    }

    func savedViews(for project: TicketID?) -> [SavedViewSummary] { views }
}

@MainActor
final class TicketsSurfaceTests: XCTestCase {
    private let projects = [PageProject(id: "p", name: "First"), PageProject(id: "q", name: "Second")]
    private let view = UUID()
    private var seq = 0

    private func makeSurface() -> (TicketsSurface, RecordingTicketSink, RecordingTicketWindow) {
        let sink = RecordingTicketSink()
        let window = RecordingTicketWindow()
        let surface = TicketsSurface(
            DummyReader(),
            projects: projects,
            start: TicketsSurfaceStart(tab: "tickets", projectID: "p"),
            sink: sink,
            window: window
        )
        return (surface, sink, window)
    }

    private func address(_ path: String, in surface: TicketsSurface) throws -> PageAddress {
        try PageAddress(path, route: NativeProjection.route(path, in: surface.routes))
    }

    private func deliver(_ json: String, _ path: String, to surface: TicketsSurface) throws {
        let value = try JSONDecoder().decode(WatchValue.self, from: Data(json.utf8))
        try surface.delivered(PageValue(value), for: try address(path, in: surface))
    }

    @discardableResult
    private func ask(_ kind: String, _ fields: [String: String], on surface: TicketsSurface) async throws -> [String: String] {
        seq += 1
        let body = fields.merging(["view": "v", "version": "1", "number": "\(seq)", "operation": kind]) { $1 }
        _ = try DesktopRequest(body, view: "v", after: seq - 1, rules: surface.requests)
        let req = PageRequest(kind: kind, fields: fields, view: view, number: seq)
        if let immediate = try surface.received(req) { return immediate }
        return try await surface.perform(req)
    }

    func testAllDocumentedRoutesAreAcceptedAndForbiddenPathsRefused() throws {
        let (surface, _, _) = makeSurface()
        let filter = Data(#"{"view":{"surface":"trash"}}"#.utf8).base64EncodedString()
            .replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")
        let allowed = [
            "/v1/tickets?limit=50&filter=\(filter)",
            "/v1/projects/p1_70/tickets?ids=t1,t2&facets=none",
            "/v1/projects?state=archived",
            "/v1/projects/p1_70?more=1",
            "/v1/projects/p1_70/triages?state=past&text=release",
            "/v1/projects/p1_70/triages/g1/stays?state=current&limit=50",
            "/v1/projects/p1_70/triages/g1/batches?limit=50",
            "/v1/projects/p1_70/batches/b1?members=abc",
            "/v1/projects/p1_70/epics?archived=true&text=ui",
            "/v1/projects/p1_70/history?triage_id=g1&kind=message",
            "/v1/projects/p1_70/tickets/t1",
            "/v1/projects/p1_70/tickets/t1/attachments?more=1",
            "/v1/projects/p1_70/tickets/t1/earlier-files?limit=50",
            "/v1/projects/p1_70/tickets/t1/requests?limit=50",
            "/v1/projects/p1_70/tickets/t1/health",
            "/v1/projects/p1_70/tickets/t1/sources?limit=50",
            "/v1/projects/p1_70/tickets/t1/submissions?limit=50",
            "/v1/projects/p1_70/tickets/t1/submissions/m1",
            "/v1/projects/p1_70/messages/msg1",
            "/v1/projects/p1_70/messages/msg1/deliveries?limit=50",
            "/v1/agents?project_id=p1_70&limit=50",
        ]
        for path in allowed {
            let addr = try address(path, in: surface)
            XCTAssertTrue(surface.accepts(addr), path)
        }
        let refused = [
            "/v1/projects/p1_70/tickets?ids=t1&cursor=abc",
            "/v1/projects/p1_70/history?limit=50",
            "/v1/projects/p1_70/history?task_id=t1&triage_id=g1",
        ]
        for path in refused {
            let addr = try address(path, in: surface)
            XCTAssertFalse(surface.accepts(addr), path)
        }
        for badRoute in ["/v1/commands/task_edit", "/v1/queries/storage_status", "/v1/projects?state=active"] {
            XCTAssertThrowsError(try address(badRoute, in: surface), badRoute)
        }
    }

    func testReplyFieldsExcludeEverySecretAndBareKey() {
        let (surface, _, _) = makeSurface()
        let forbidden = [
            "key", "working_directory", "host_path", "workspace_path", "local_path",
            "claim_token", "attempt_token", "session_token", "direction_cursor",
            "destination_token", "membership_snapshot", "lease_id", "hold_id",
            "object_key", "proof_id", "signature", "owner_signature",
        ]
        for secret in forbidden {
            XCTAssertFalse(surface.replyFields.contains(secret), secret)
        }
        XCTAssertTrue(surface.replyFields.contains("ticket.key"))
        XCTAssertTrue(surface.replyFields.contains("summary.key"))
        XCTAssertEqual(surface.cursorNames, ["next_cursor": "cursor", "more_members": "members"])
    }

    func testHandlesIssueRandomTokensAndRefuseEarlierFilesOnHandOut() async throws {
        let (surface, sink, _) = makeSurface()
        let sha = String(repeating: "a", count: 64)
        try deliver(
            #"{"item":{"summary":{"id":"t1","project_id":"p","key":"CL-1","revision":"4"},"brief":"See https://example.com/spec and http://bad.invalid","acceptance":[]}}"#,
            "/v1/projects/p1_70/tickets/t1", to: surface
        )
        try deliver(
            #"{"project_id":"p","parent_id":"t1","rows":[{"id":"f1","project_id":"p","task_id":"t1","revision":"9","version":"2","sha256":"\#(sha)"}]}"#,
            "/v1/projects/p1_70/tickets/t1/attachments?more=1", to: surface
        )
        try deliver(
            #"{"project_id":"p","parent_id":"t1","rows":[{"id":"e1","project_id":"p","task_id":"t1","revision":"3"}]}"#,
            "/v1/projects/p1_70/tickets/t1/earlier-files", to: surface
        )
        let reply = try await ask("handles", ["project_id": "p", "task_id": "t1"], on: surface)
        let parsed = try JSONSerialization.jsonObject(with: Data(try XCTUnwrap(reply["handles"]).utf8)) as? [String: [[String: String]]]
        let fileHandle = try XCTUnwrap(parsed?["files"]?.first?["handle"])
        let earlierHandle = try XCTUnwrap(parsed?["earlier_files"]?.first?["handle"])
        let linkHandle = try XCTUnwrap(parsed?["links"]?.first?["handle"])
        XCTAssertEqual(fileHandle.count, 32)
        XCTAssertEqual(earlierHandle.count, 32)
        XCTAssertEqual(linkHandle.count, 32)

        // file_manage accepts both linked file and earlier file handles.
        _ = try await ask("file_manage", ["project_id": "p", "task_id": "t1", "handle": fileHandle], on: surface)
        _ = try await ask("file_manage", ["project_id": "p", "task_id": "t1", "handle": earlierHandle], on: surface)

        // hand_out accepts linked file and verified https link, and REFUSES earlier file and raw URL.
        _ = try await ask("hand_out", ["project_id": "p", "handle": fileHandle], on: surface)
        _ = try await ask("hand_out", ["project_id": "p", "handle": linkHandle], on: surface)
        for refusedHandle in [earlierHandle, "https://example.com/spec", "00000000000000000000000000000000"] {
            do {
                _ = try await ask("hand_out", ["project_id": "p", "handle": refusedHandle], on: surface)
                XCTFail("Expected refusal for handle \(refusedHandle)")
            } catch {}
        }
        XCTAssertEqual(sink.intents.count, 4)

        // Scope change bumps handle generation and invalidates old handles immediately.
        surface.scope(to: [projects[0]])
        do {
            _ = try await ask("hand_out", ["project_id": "p", "handle": linkHandle], on: surface)
            XCTFail("Expected refusal after scope generation change")
        } catch {}
    }

    private func deliverSingleTicket(on surface: TicketsSurface, revision: String = "7") throws {
        try deliver(
            #"{"tickets_page":{"project_id":"p","units":[{"ticket":{"id":"t1","project_id":"p","key":"CL-1","revision":"\#(revision)"}}]}}"#,
            "/v1/projects/p1_70/tickets", to: surface
        )
    }

    func testFilesAddRefusesStaleControlAfterListRefreshUntilDetailMatches() async throws {
        let (surface, sink, _) = makeSurface()
        let path = "/v1/projects/p1_70/tickets/t1"
        let old = ["project_id": "p", "task_id": "t1", "revision": "5"]
        try deliver(#"{"item":{"summary":{"id":"t1","project_id":"p","key":"CL-1","revision":"5"}}}"#, path, to: surface)
        try await ask("ticket_selection", old, on: surface)
        try deliverSingleTicket(on: surface, revision: "6")
        do {
            try await ask("files_add", ["project_id": "p", "task_id": "t1"], on: surface)
            XCTFail("Accepted a missing revision")
        } catch WatchIssue.denied {}
        for fields in [old, ["project_id": "p", "task_id": "t1", "revision": "8"]] {
            do {
                try await ask("files_add", fields, on: surface)
                XCTFail("Substituted a list revision")
            } catch is PageRefusal {}
        }
        XCTAssertEqual(sink.intents.count, 1)
        let current = ["project_id": "p", "task_id": "t1", "revision": "6"]
        try deliver(#"{"item":{"summary":{"id":"t1","project_id":"p","key":"CL-1","revision":"6"}}}"#, path, to: surface)
        try await ask("ticket_selection", current, on: surface)
        try await ask("files_add", current, on: surface)
        let displayed = DisplayedRevision(project: TicketID("p"), id: TicketID("t1"), revision: TicketID("6"))
        XCTAssertEqual(sink.intents.count, 3)
        XCTAssertEqual(sink.intents.last, .filesAdd(displayed))
    }

    func testBulkFormResolvesRevisionsFromHostAndRefusesForeignOrOverlappingRequests() async throws {
        let (surface, sink, _) = makeSurface()
        try deliverSingleTicket(on: surface)
        _ = try await ask("bulk_form", ["project_id": "p", "change": "status", "task_ids": #"["t1"]"#], on: surface)
        guard case .bulkForm(let bulk) = sink.intents.last else { return XCTFail("Expected bulkForm intent") }
        XCTAssertEqual(bulk.targets, [DisplayedRevision(project: TicketID("p"), id: TicketID("t1"), revision: TicketID("7"))])

        // Undisplayed ticket refused.
        do {
            _ = try await ask("bulk_form", ["project_id": "p", "change": "status", "task_ids": #"["t999"]"#], on: surface)
            XCTFail("Expected refusal for undisplayed task")
        } catch {}

        // Overlapping request while native control is open refused.
        sink.isPresentingControl = true
        do {
            _ = try await ask("ticket_form", ["project_id": "p", "task_id": "t1", "revision": "7", "form": "archive"], on: surface)
            XCTFail("Expected refusal while a native control is open")
        } catch {}
    }

    func testChangeFamiliesMatchSharedContractAndPlaceNoteStripsSearchText() throws {
        let (surface, _, _) = makeSurface()
        let sharedURL = URL(filePath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .appending(path: "Shared/change-families.json")
        let data = try Data(contentsOf: sharedURL)
        let fixture = try JSONDecoder().decode(WatchValue.self, from: data)
        for row in fixture["cases"].array {
            let family = try XCTUnwrap(row["family"].string)
            let expected = Set(row["classes"].array.compactMap(\.string))
            let actual = Set(surface.classes(of: PageChange(kind: "changed", family: family, project: PageID("p"))))
            XCTAssertEqual(actual, expected, family)
        }
        for quiet in fixture["quiet_families"].array.compactMap(\.string) {
            XCTAssertEqual(surface.classes(of: PageChange(kind: "changed", family: quiet, project: PageID("p"))), [], quiet)
        }
        try deliver(
            #"{"tickets_page":{"project_id":"p","units":[{"ticket":{"id":"t1","project_id":"p","key":"CL-1","revision":"7"}}]}}"#,
            "/v1/projects/p1_70/tickets", to: surface
        )
        let rawPlace = try JSONDecoder().decode(WatchValue.self, from: Data(#"{"kind":"tickets","tab":"tickets","project":"p","search":"secret query","open":{"kind":"ticket","project":"p","id":"t1"},"anchors":[{"item":"ticket:[\"p\",\"t1\"]","top":12}]}"#.utf8))
        let note = try XCTUnwrap(surface.kept(of: PageValue(rawPlace)))
        XCTAssertFalse(note.contains("secret query"))
        XCTAssertTrue(note.contains(#""kind":"tickets""#))
        XCTAssertTrue(note.contains(#""id":"t1""#))
    }

    func testArchivingClearsTheStripRefusesOldEditsAndStillOffersRestore() async throws {
        let (surface, sink, _) = makeSurface()
        try deliverSingleTicket(on: surface)
        let selection = ["project_id": "p", "task_id": "t1", "revision": "7"]
        try await ask("ticket_selection", selection, on: surface)
        surface.scope(to: [PageProject(id: "p", name: "First", archived: true), projects[1]])
        XCTAssertEqual(sink.intents.last, .deselect)
        for (kind, fields) in [("ticket_selection", selection), ("new_ticket", ["project_id": "p"]),
                               ("files_add", selection)] {
            do {
                try await ask(kind, fields, on: surface)
                XCTFail("Archived project accepted \(kind)")
            } catch is PageRefusal {}
        }
        try await ask("native_sheet", ["project_id": "p", "sheet": "project_settings"], on: surface)
        XCTAssertEqual(sink.intents.last, .nativeSheet(project: TicketID("p"), sheet: .projectSettings))
        surface.scope(to: projects)
        try await ask("new_ticket", ["project_id": "p"], on: surface)
        XCTAssertEqual(sink.intents.last, .newTicket(project: TicketID("p"), epic: nil))
    }

    func testReviewFormAcceptsFindingRequestAndTargetIDsAndRefusesConflicts() async throws {
        let (surface, sink, _) = makeSurface()
        try deliverSingleTicket(on: surface)
        try deliver(
            #"{"project_id":"p","parent_id":"t1","rows":[{"id":"find-1","project_id":"p","task_id":"t1","kind":"finding","request_id":"rr-1"}]}"#,
            "/v1/projects/p1_70/tickets/t1/review", to: surface
        )
        for (field, id) in [("finding_id", "find-1"), ("request_id", "rr-1"), ("target_id", "find-1")] {
            _ = try await ask("review_form", ["project_id": "p", "task_id": "t1", "form": "waive", field: id], on: surface)
            guard case .reviewForm(let intent) = sink.intents.last else { return XCTFail("Expected reviewForm") }
            XCTAssertEqual(intent.targetID, TicketID(id))
        }
        do {
            _ = try await ask("review_form", ["project_id": "p", "task_id": "t1", "form": "waive", "request_id": "rr-1", "finding_id": "find-1"], on: surface)
            XCTFail("Expected refusal when multiple target fields are provided")
        } catch {}
    }
}

extension TicketsSurfaceTests {
    func testRetiredPageSwitchIsNeitherAdvertisedNorAccepted() async throws {
        let (surface, sink, _) = makeSurface()
        XCTAssertFalse(surface.capabilities.contains("native_page"))
        XCTAssertNil(surface.requests["native_page"])
        for fields: [String: String] in [[:], ["project_id": "p", "page": "epics"]] {
            let request = PageRequest(kind: "native_page", fields: fields, view: view, number: 1)
            do {
                _ = try await surface.perform(request)
                XCTFail("Retired switch was accepted")
            } catch is PageRefusal {}
        }
        XCTAssertTrue(sink.intents.isEmpty)
    }

    func testListReadsApplyTheSameSourceFilterRulesAsSavedViews() throws {
        let (surface, _, _) = makeSurface()
        for (provider, expected) in [("github", true), ("none", false), ("bad/path", false)] {
            let view = ["surface": "tickets", "source_provider": provider, "external_state": "open"]
            let encoded = try JSONSerialization.data(withJSONObject: ["view": view]).base64EncodedString()
                .replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_")
                .replacingOccurrences(of: "=", with: "")
            let request = try address("/v1/tickets?filter=\(encoded)", in: surface)
            XCTAssertEqual(surface.accepts(request), expected)
        }
    }
}
