import ChecklistTransport
import os
import XCTest
@testable import ChecklistSharedWeb

/// What an answer can do to a page. Only a refusal of the service says that access changed.
@MainActor
final class PageAnswerTests: XCTestCase {
    private let project = PageProject(id: "p", name: "Desk")
    private let waiting = "/v1/workspace?surface=requests&project_id=p1_70&owner_inbox_kind=media&limit=50"
    private let round = "/v1/projects/p1_70/media/rounds/r"
    private var number = 0

    /// The answer of the server of release 111cbf4d for a waiting take of a round with a linked ticket, with artificial values.
    private func linkedTake(_ more: String = "") -> String {
        """
        {"data":{"answered_count":"0","has_more":false,"next_cursor":null,"open_count":"1","project_id":"p","review_count":"1",
        "review_type_count":"1","rows":[{"blocking":false,"created_at":"2026-12-25T10:00:00+00:00","form_revision":"1","id":"take",
        "kind":"media","originals":[{"candidate":null,"filename":"take.mp4","reference":null,"reference_id":"file",
        "sha256":"\(Data("take".utf8).sha256)","size":"9","take":true,"version":"1"}],"project_id":"p","review":{"candidates":1,
        "frame_rate":60.0,"round_title":"Parley at the Tower","suggestion":{"candidate":1,"disposition":"accepted",
        "id":"advice","note":"The raised bell tells the win.","source":"agent"}},"revision":"1","round_id":"r","status":"open",
        "target_id":"target","task_id":"ticket","task_key":"EX-1266"\(more),"title":"At the table"}],"schema_version":1,"snoozed_count":"0"}}
        """
    }

    /// Media review without its web view.
    private func host(_ fetch: @escaping @Sendable (ProjectionQuery) async throws -> (Data, String?)) -> DesktopHost {
        let source = PageSource(fetch: fetch, load: { _, _ in throw WatchIssue.missing })
        return DesktopHost(bundle: WebBundle(root: URL(filePath: "/nowhere")), source: source) { [project] _ in MediaSurface(project: project) }
    }

    private func ask(_ host: DesktopHost, _ operation: String, _ fields: [String: String] = [:]) async -> Wire? {
        number += 1
        let body = fields.merging(["operation": operation, "view": host.view.uuidString, "version": "1", "number": String(number)]) { $1 }
        return await withCheckedContinuation { done in
            do { try host.receive(body) { reply, _ in done.resume(returning: reply as? Wire) } }
            catch { done.resume(returning: nil) }
        }
    }

    /// A page that stands on the screen and then reads `path`, or that still starts. The answer, and why the page ended.
    private func read(_ path: String, starting: Bool = false,
                      _ fetch: @escaping @Sendable (ProjectionQuery) throws -> String) async -> (Wire?, DesktopFailure?) {
        let host = host { (Data(try fetch($0).utf8), nil) }
        defer { host.close() }
        var failure: DesktopFailure?
        host.onFailure = { failure = $0 }
        _ = await ask(host, "open")
        if !starting { _ = await ask(host, "subscribe", ["after": "view_0"]) }
        XCTAssertTrue(host.ready != starting && !host.closed)
        let reply = await ask(host, "read", ["path": path, "validator": ""])
        XCTAssertEqual(host.closed, failure != nil)
        return (reply, failure)
    }

    func testATakeOfARoundWithATicketKeepsThePageOpen() async throws {
        let answer = linkedTake(#","later_field":{"task_key":["secret"],"project_id":"foreign","next_cursor":"secret"}"#)
        let (reply, failure) = await read(waiting) { _ in answer }
        XCTAssertNil(failure, "The page closed: \(failure?.rawValue ?? "")")
        let text = try XCTUnwrap(reply?["body"] as? String)
        for hidden in ["task_key", "EX-1266", "later_field", "foreign", "secret"] { XCTAssertFalse(text.contains(hidden), hidden) }
        let sent = try JSONDecoder().decode(WatchValue.self, from: Data(text.utf8))["data"]
        var expected = try JSONDecoder().decode(WatchValue.self, from: Data(linkedTake().utf8))["data"].fields
        var row = try XCTUnwrap(expected["rows"]?.array.first).fields
        row["task_key"] = nil
        expected["rows"] = .array([.object(row)])
        XCTAssertEqual(sent, .object(expected), "Only the name that the page does not list is gone")
    }

    func testThePageHearsOnlyListedNamesAndTheLogHearsNoValue() throws {
        let heard = OSAllocatedUnfairLock(initialState: [String]())
        var projection = DesktopProjection(fields: MediaSurface.fields, cursorNames: MediaSurface.cursorNames) { name in
            heard.withLock { $0.append(name) }
        }
        let query = ProjectionQuery(["v1", "owner", "web", "v1", "workspace"], projectID: "p")
        _ = try projection.project(Data(linkedTake(#","key":"private"}, {"id":"b","project_id":"p","task_key":"EX-2""#).utf8), query: query,
                                   owners: ["p".opaqueID], epoch: 0)
        XCTAssertEqual(heard.withLock { $0.sorted() }, ["key", "task_key", "task_key"], "`key` is listed below a ticket only")

        let noted = OSAllocatedUnfairLock(initialState: Set<String>())
        XCTAssertTrue(PageLog.isFirst("task_key", in: noted))
        XCTAssertFalse(PageLog.isFirst("task_key", in: noted), "Once in a run")
        for name in ["task_key", "sha256", "host_allowlist_templates"] { XCTAssertEqual(PageLog.field(name), name) }
        for data in ["4f0c-77", "The raised bell", "Task", "", "ключ", "a\nb", String(repeating: "a", count: 41),
                     "a" + Data("take".utf8).sha256.dropFirst(), "da39a3ee5e6b4b0d3255bfef95601890afd80709", "d41d8cd98f00b204e9800998ecf8427e"] {
            XCTAssertEqual(PageLog.field(data), "(not a field name)", "A key can be data")
        }
        for index in 0..<200 { _ = PageLog.isFirst("field_\(index)", in: noted) }
        XCTAssertEqual(noted.withLock { $0.count }, 64)
    }

    func testOnlyARefusalOfTheServiceSaysThatAccessChanged() async {
        for refusal in [ClientError.refused(status: 401, code: nil), .refused(status: 403, code: "FORBIDDEN"),
                        .refused(status: 404, code: "SCOPE_DENIED"), .revoked] {
            let (reply, failure) = await read(waiting) { _ in throw refusal }
            XCTAssertEqual(failure, .revoked)
            XCTAssertNil(reply)
        }
        // The page hears whether the service is busy or away, or refuses this read. It says so beside that list, also when it has just opened.
        for (refusal, status) in [(ClientError.offline, 503), (.refused(status: 500, code: nil), 503), (.refused(status: 429, code: nil), 503),
                                  (.refused(status: 404, code: "NOT_FOUND"), 404)] {
            for starting in [false, true] {
                let (reply, failure) = await read(waiting, starting: starting) { _ in throw refusal }
                XCTAssertNil(failure)
                XCTAssertEqual(reply?["status"] as? Int, status, "\(refusal)")
            }
        }
    }

    /// Every other list of the page stays, and this one says that it could not be loaded. A page that still starts opens without it.
    func testAnAnswerThatTheAppCannotUseCostsThePageOnlyThatRead() async {
        let foreign = linkedTake().replacingOccurrences(of: #""project_id":"p""#, with: #""project_id":"q""#)
        let other = #"{"data":{"item":{"summary":{"id":"s","project_id":"p"}}}}"#
        for (path, answer) in [(waiting, foreign), (round, other), (waiting, #"{"data":[]}"#), (waiting, "no JSON")] {
            for starting in [false, true] {
                let (reply, failure) = await read(path, starting: starting) { _ in answer }
                XCTAssertNil(failure, answer)
                XCTAssertNil(reply)
            }
        }
    }

    func testAnAddressThatThePageMayNotAskStaysInTheApp() async {
        let asked = OSAllocatedUnfairLock(initialState: 0)
        let (reply, failure) = await read(round + "/items?filter=e31") { _ in
            asked.withLock { $0 += 1 }
            return "{}"
        }
        XCTAssertNil(reply)
        XCTAssertNil(failure)
        XCTAssertEqual(asked.withLock { $0 }, 0)
    }

    func testTheLogNamesARefusedReadWithoutAnyValue() throws {
        let path = waiting + "&cursor=" + String(repeating: "a", count: 64)
        let route = try NativeProjection.route(path, in: MediaSurface.routes)
        XCTAssertEqual(route.shape, "workspace cursor limit owner_inbox_kind project_id surface")
        let item = try NativeProjection.route(round + "/items/private-id", in: MediaSurface.routes)
        XCTAssertEqual(item.shape, "projects/{project}/media/rounds/{id}/items/{id}")
    }

    func testAProjectWhoseAccessEndedTakesNoPlaceInTheWindow() {
        let many = (0..<PageScope.limit).map { PageProject(id: "p\($0)", name: "Project") }
        let scope = PageScope(many), more = many + [PageProject(id: "new", name: "Project")]
        XCTAssertTrue(scope.overflows(more))
        XCTAssertTrue(scope.end("p0"))
        XCTAssertFalse(scope.overflows(more), "One of the 2,049 is not shown any more")
        XCTAssertTrue(scope.replace(with: more))
        XCTAssertEqual(scope.projects.count, PageScope.limit)
    }

    func testTheWindowSaysWhyItsProjectsEndedThePage() {
        let many = (0...PageScope.limit).map { PageProject(id: "p\($0)", name: "Project") }
        for (projects, reason) in [([PageProject](), DesktopFailure.revoked), (many, .scope)] {
            let host = host { _ in throw WatchIssue.missing }
            var failure: DesktopFailure?
            host.onFailure = { failure = $0 }
            host.follow(projects)
            XCTAssertEqual(failure, reason)
            XCTAssertTrue(host.closed && host.scope.projects.isEmpty)
        }
    }
}
