import ChecklistTestSurface
import ChecklistTransport
import WebKit
import XCTest
@testable import ChecklistSharedWeb

/// A scripted service for two projects. It counts what leaves the app.
actor BoardService {
    private(set) var sent: [ProjectionQuery] = []
    private var rows = ["a", "b"]
    private var gate: CheckedContinuation<Void, Never>?
    private var holds = false
    private var isAway = false

    func goAway() { isAway = true }
    func show(_ projects: [String]) { rows = projects }
    func hold() { holds = true }
    var isHolding: Bool { gate != nil }
    func release() {
        holds = false
        gate?.resume()
        gate = nil
    }

    static func row(_ project: String) -> String {
        """
        {"id":"r-\(project)","project_id":"\(project)","task_id":null,"revision":"1","form_revision":"1","kind":"request","target_id":null,
        "round_id":null,"title":"Question of \(project)","status":"open","blocking":false,"created_at":"2026-12-26T12:00:00Z"}
        """
    }

    func read(_ query: ProjectionQuery) async throws -> (Data, String?) {
        sent.append(query)
        if isAway { throw ClientError.refused(status: 503, code: nil) }
        let project = NativeProjection.projectID(selector: query.path.count > 5 ? query.path[5] : "") ?? ""
        let page = #""schema_version":1,"has_more":false"#, object = #""version":"1","sha256":"\#(Fixture.pixel.sha256)""#
        var body: String
        switch query.path.last {
        case "tickets":
            body = #"{"schema_version":1,"tickets_page":{"project_id":null,"units":[],"counts":{"scoped":"0","matched":"0","categories":[]},"# +
                #""facets":{"statuses":[],"tags":[],"epics":[],"triages":[]},"has_more":false,"next_cursor":null}}"#
        case "triages":
            body = #"{\#(page),"project_id":"\#(project)","next_cursor":"secret-next","rows":[{"id":"t","project_id":"\#(project)","more_members":"secret-members"}]}"#
        case "attachments":
            body = #"{\#(page),"project_id":"\#(project)","next_cursor":null,"rows":[{"id":"f","task_id":"t","project_id":"\#(project)",\#(object)}]}"#
        default:
            body = """
            {\(page),"project_id":null,"parent_id":null,"next_cursor":null,"rows":[\(rows.map(Self.row).joined(separator: ","))],
            "open_count":"\(rows.count)","snoozed_count":"0","answered_count":"0","review_count":"0","review_type_count":"0"}
            """
        }
        if holds { await withCheckedContinuation { gate = $0 } }
        body = #"{"data":\#(body)}"#
        return (Data(body.utf8), nil)
    }
}

@MainActor
final class PageSurfaceTests: XCTestCase {
    static let projects = [PageProject(id: "a", name: "First"), PageProject(id: "b", name: "Second")]
    private let triages = "/v1/projects/p1_61/triages", files = "/v1/projects/p1_61/tickets/t/attachments"

    /// Only the registry knows the page. The host gets a closure and no name.
    static func open(_ service: BoardService, bundle: WebBundle? = nil, projects: [PageProject] = projects) throws -> (DesktopHost, BoardSurface) {
        let pages = PageRegistry()
        var made: BoardSurface?
        BoardSurface.register(in: pages, projects: projects) { made = $0 }
        XCTAssertNil(pages.page("media"))
        let source = PageSource(fetch: { try await service.read($0) }, load: { key, size in
            try VerifiedAsset(key: key, version: 1, expectedSize: size ?? Int64(Fixture.pixel.count), bytes: Fixture.pixel)
        })
        let host = try DesktopHost(bundle: bundle ?? WebBundle(root: URL(filePath: "/nowhere")), source: source, make: XCTUnwrap(pages.page("board")))
        return try (host, XCTUnwrap(made))
    }

    private func event(_ project: String?, _ kind: String = "grant_revoked", family: String? = nil) throws -> ResourceInvalidation {
        var fields = ["event_id": "secret", "kind": kind, "entity_id": "x"]
        fields["project_id"] = project
        fields["entity_kind"] = family
        return try JSONDecoder().decode(ResourceInvalidation.self, from: JSONEncoder().encode(fields))
    }

    private func assertRefused(_ surface: BoardSurface, _ path: String, line: UInt = #line) async {
        do { _ = try await surface.reader.read(PageAddress(path)); XCTFail("Read " + path, line: line) }
        catch { XCTAssertFalse(String(describing: error).contains("secret"), line: line) }
    }

    func testReaderPagesWithTwoCursorNamesAndRefusesAllElse() async throws {
        let service = BoardService(), (host, surface) = try Self.open(service)
        let page = try await surface.reader.read(PageAddress(triages))
        let next = try XCTUnwrap(page["next_cursor"].text), members = try XCTUnwrap(page["rows"].rows.first?["more_members"].text)
        XCTAssertFalse((next + members).contains("secret"))
        _ = try await surface.reader.read(PageAddress(triages + "?cursor=" + next))
        _ = try await surface.reader.read(PageAddress(triages + "?members=" + members))
        let sent = await service.sent
        XCTAssertEqual(sent.map { $0.arguments.map { $0.name + "=" + ($0.value ?? "") } }, [[], ["cursor=secret-next"], ["members=secret-members"]])
        XCTAssertEqual(sent.map(\.projectID), ["a", "a", "a"])
        for path in ["?cursor=" + members, "?members=" + next, "?cursor=secret-next", "?limit=50&cursor=" + next, "?limit=49", "?order=x",
                     "?limit=1&limit=2"] {
            await assertRefused(surface, triages + path)
        }
        for path in ["/v1/projects/p1_62/triages?cursor=" + next, "/v1/projects/p1_63/triages", "/v1/projects/p1_61/epics", "/v1/projects",
                     "/v1/commands/human_request_answer", "/v1/workspace", "/v1/workspace?surface=requests&project_id=p1_63",
                     "/v1/agents/s/received?message_id=m"] {
            await assertRefused(surface, path)
        }
        host.close()
        await assertRefused(surface, triages)
        let count = await service.sent.count
        XCTAssertEqual(count, 3, "A refused read left the app")
        XCTAssertTrue(surface.ended)
    }

    func testOnlyAFileThatAReplyNamedCanBeOpened() async throws {
        let service = BoardService(), (host, surface) = try Self.open(service)
        let place = PageFile.Attachment(ticket: PageID("t"), id: PageID("f"), representation: "original")
        let file = try PageFile(place, project: Self.projects[0], version: "1", digest: Fixture.pixel.sha256)
        do { _ = try await surface.reader.bytes(of: file); XCTFail("Opened before it was shown") } catch {}
        _ = try await host.scheme.files.reads.read(files, validator: "")
        let bytes = try await surface.reader.bytes(of: file)
        XCTAssertEqual(bytes.bytes, Fixture.pixel)
        XCTAssertEqual(bytes.mediaType, "image/png")
        let other = PageFile.Attachment(ticket: PageID("t"), id: PageID("g"), representation: "original")
        for wrong in [try PageFile(place, project: Self.projects[1], version: "1", digest: Fixture.pixel.sha256),
                      try PageFile(place, project: Self.projects[0], version: "2", digest: Fixture.pixel.sha256),
                      try PageFile(place, project: Self.projects[0], version: "1", digest: Data("x".utf8).sha256),
                      try PageFile(place, project: PageProject(id: "c", name: "Foreign"), version: "1", digest: Fixture.pixel.sha256),
                      try PageFile(other, project: Self.projects[0], version: "1", digest: Fixture.pixel.sha256)] {
            do { _ = try await surface.reader.bytes(of: wrong); XCTFail("Opened \(wrong)") } catch {}
        }
        host.close()
        do { _ = try await surface.reader.bytes(of: file); XCTFail("Opened after the end") } catch {}
    }

    func testAReplyWithARowOfAnotherProjectIsRefusedWhole() async throws {
        let service = BoardService(), (host, surface) = try Self.open(service)
        defer { host.close() }
        await service.show(["a", "c"])
        let list = "/v1/workspace?surface=requests"
        do { _ = try await host.scheme.files.reads.read(list, validator: ""); XCTFail("Foreign row") }
        catch { XCTAssertEqual(error as? WatchIssue, .changed) }
        await service.show(["a", "b"])
        do { _ = try await host.scheme.files.reads.read(list + "&project_id=p1_61", validator: ""); XCTFail("Row of the other project") }
        catch { XCTAssertEqual(error as? WatchIssue, .denied) }
        XCTAssertTrue(surface.shown.isEmpty && !host.closed)
        _ = try await host.scheme.files.reads.read(list, validator: "")
        XCTAssertEqual(surface.shown.compactMap { $0["project_id"].text }, ["a", "b"])
    }

    func testRevokingOneProjectClearsOnlyThatOne() async throws {
        let service = BoardService(), (host, surface) = try Self.open(service)
        var frames = [Wire](), failure: DesktopFailure?, kept: String?
        host.stream.send = { frames.append($0) }
        host.onFailure = { failure = $0 }
        host.keep = { kept = $0 }
        try host.stream.subscribe(after: "view_0")
        let reads = host.scheme.files.reads, list = "/v1/workspace?surface=requests"
        for path in [files, list] { _ = try await reads.read(path, validator: "") }
        let place = PageFile.Attachment(ticket: PageID("t"), id: PageID("f"), representation: "preview")
        let file = try PageFile(place, project: Self.projects[0], version: "1", digest: Fixture.pixel.sha256)
        let handle = try await host.scheme.files.open(file.key)
        let page = try await surface.reader.read(PageAddress("/v1/projects/p1_62/triages")), next = try XCTUnwrap(page["next_cursor"].text)
        await service.hold()
        // A read of the project itself has no foreign row that would give it away.
        let late = Task { try await reads.read(files, validator: "") }
        while await !service.isHolding { await Task.yield() }

        host.stream.receive([try event("a"), try event("b", "updated", family: "request")], reset: false)
        await service.release()
        do { _ = try await late.value; XCTFail("A read from before the end arrived") } catch {}
        XCTAssertEqual(frames.map { $0["type"] as? String }, ["reset"])
        XCTAssertEqual(surface.projects.map(\.id), ["b"])
        XCTAssertEqual(surface.shown.compactMap { $0["project_id"].text }, ["b"])
        XCTAssertEqual(kept, "")
        XCTAssertThrowsError(try host.scheme.files.asset(handle))
        let bootstrap = try host.scope.bootstrap(sequence: 1)["body"] as? String
        XCTAssertFalse(bootstrap?.contains("First") == true)
        for path in [triages, "/v1/projects/p1_62/triages?cursor=" + next] { await assertRefused(surface, path) }
        _ = try await surface.reader.read(PageAddress("/v1/projects/p1_62/triages"))

        // An older list of the window cannot bring it back. A new grant can, after a list without it.
        host.follow(Self.projects)
        XCTAssertEqual(host.scope.projects.map(\.id), ["b"])
        host.follow([Self.projects[1]])
        host.follow(Self.projects)
        XCTAssertEqual(host.scope.projects.map(\.id), ["a", "b"])
        XCTAssertFalse(host.closed)
        host.stream.receive([try event("a"), try event("b")], reset: false)
        XCTAssertEqual(failure, .revoked)
        XCTAssertTrue(host.closed && surface.ended)
    }

    /// To follow the changes again says nothing about the rows that stand on the page. Its word about them counts only when it is newer than the loss.
    func testAPageThatLostAProjectIsShownOnlyWhenItSaysThatItForgotIt() async throws {
        let (host, _) = try Self.open(BoardService())
        defer { host.close() }
        var shown = 0, number = 0
        host.onOpen = { shown += 1 }
        func tell(_ operation: String, _ after: String? = nil) async -> Bool {
            number += 1
            var body = ["operation": operation, "view": host.view.uuidString, "version": "1", "number": String(number)]
            body["after"] = after
            return await withCheckedContinuation { done in
                do { try host.receive(body) { reply, _ in done.resume(returning: reply != nil) } } catch { done.resume(returning: false) }
            }
        }
        for (operation, after) in [("open", nil), ("forgot", "view_0"), ("subscribe", "view_0")] { _ = await tell(operation, after) }
        XCTAssertEqual(shown, 1)
        host.end("a")
        for (operation, after) in [("unsubscribe", nil), ("forgot", "view_0"), ("subscribe", "view_1"), ("unsubscribe", nil), ("forgot", "view_1")] {
            let isTaken = await tell(operation, after)
            XCTAssertTrue(isTaken && shown == 1, operation)
        }
        _ = await tell("subscribe", "view_1")
        XCTAssertEqual(shown, 2)
        let isTaken = await tell("forgot", "view_9")
        XCTAssertFalse(isTaken, "A place that the stream has not reached")
    }

    func testLiveChangesNameTheirClassesAndANewNameKeepsThePage() throws {
        let (host, surface) = try Self.open(BoardService())
        defer { host.close() }
        var frames = [Wire]()
        host.stream.send = { frames.append($0) }
        try host.stream.subscribe(after: "view_0")
        host.stream.receive([try event("a", "updated", family: "request"), try event("c", "updated", family: "request"),
                             try event("b", "updated", family: "note")], reset: false)
        host.follow([PageProject(id: "a", name: "Renamed"), Self.projects[1]])
        host.follow([PageProject(id: "a", name: "Renamed"), Self.projects[1]])
        XCTAssertEqual(frames.map { $0["classes"] as? [String] }, [["needs_you"], ["projects"]])
        XCTAssertEqual(frames.map { $0["project"] as? String }, ["a", "a"])
        XCTAssertFalse(String(describing: frames).contains("secret"))
        XCTAssertEqual(surface.projects.first?.name, "Renamed")
        host.follow(Self.projects + [PageProject(id: "c", name: "Third")])
        XCTAssertEqual(frames.last?["type"] as? String, "reset")
    }

    func testScopeHoldsAtMostTwoThousandAndFortyEightProjects() throws {
        let many = (0..<PageScope.limit).map { PageProject(id: "p\($0)", name: "Project \($0)") }
        XCTAssertEqual(PageScope(many).projects.count, 2_048)
        let (host, _) = try Self.open(BoardService(), projects: many + [Self.projects[0]])
        var failure: DesktopFailure?
        host.onFailure = { failure = $0 }
        XCTAssertNil(host.start(pin: ""))
        XCTAssertEqual(failure, .scope)
    }

    func testOneEventOfADeviceServesOneRequest() throws {
        func click(_ type: NSEvent.EventType, _ time: TimeInterval) throws -> NSEvent {
            try XCTUnwrap(NSEvent.mouseEvent(with: type, location: .zero, modifierFlags: [], timestamp: time, windowNumber: 0,
                                             context: nil, eventNumber: 0, clickCount: 1, pressure: 1))
        }
        var press = PagePress()
        press.began(try click(.leftMouseDown, 10))
        XCTAssertFalse(press.take(at: 10.1), "A made event counts as a press")
        press.genuine = { _ in true }
        for (now, allowed) in [(9.9, false), (10, true), (10.5, true), (10.501, false)] {
            press.began(try click(.leftMouseDown, 10))
            XCTAssertEqual(press.take(at: now), allowed, "\(now)")
            XCTAssertFalse(press.take(at: now), "The event served twice")
        }
        press.began(try click(.leftMouseDown, 10))
        press.ended(try click(.leftMouseUp, 13))
        XCTAssertTrue(press.take(at: 13.2), "A long hold is one press")
        press.ended(try click(.leftMouseUp, 13.3))
        XCTAssertFalse(press.take(at: 13.4), "The release of a used press")
    }
}
