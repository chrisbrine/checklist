@testable import ChecklistSharedWeb
import Foundation
import XCTest

@MainActor
private final class ConfirmationPage: PageSurface {
    let title = "Overview"
    let start = ["surface": "overview"]
    let routes: [PageRoute] = []
    let capabilities = ["clear_digest"]
    let cursorNames: [String: String] = [:]
    let replyFields: Set<String> = []
    let requests = ["clear_digest": PageRequestRule(["project_id", "visit"], press: true)]
    var projects = PageSurfaceTests.projects
    var callbacks: [@MainActor @Sendable ([String: String]?) -> Void] = []

    func offer(_ request: PageRequest, reply: @escaping @MainActor @Sendable ([String: String]?) -> Void) {
        callbacks.append(reply)
    }

    func perform(_ request: PageRequest) async throws -> [String: String] {
        XCTFail("No press was received")
        throw PageRefusal()
    }

    func delivered(_ reply: PageValue, for address: PageAddress) throws {}
    func lists(_ file: PageFile) -> Bool { false }
    func classes(of change: PageChange) -> [String] { [] }
    func scope(to projects: [PageProject]) { self.projects = projects }
    func end() { projects = [] }
}

@MainActor
final class WorkspaceOfferTests: XCTestCase {
    private var answers: [[String: String]] = []
    private var errors: [String] = []

    private func record(_ answer: Any?, _ error: String?) {
        if let error { errors.append(error) }
        if let answer = answer as? [String: String] { answers.append(answer) }
    }

    private func make(_ page: ConfirmationPage) -> DesktopHost {
        let source = PageSource(fetch: { _ in throw PageRefusal() }, load: { _, _ in throw PageRefusal() })
        let host = DesktopHost(bundle: WebBundle(root: URL(filePath: "/nowhere")), source: source) { _ in page }
        host.scheme.adapterReady = true
        return host
    }

    private func clear(_ host: DesktopHost, number: String = "1", project: String = "a") throws {
        try host.receive(["view": host.view.uuidString, "version": "1", "number": number, "operation": "clear_digest",
                          "project_id": project, "visit": "original"], reply: record)
    }

    func testSynchronousPageKeepsItsOriginalNativeAcknowledgment() throws {
        let (host, board) = try PageSurfaceTests.open(BoardService())
        defer { host.close() }
        host.scheme.adapterReady = true
        try host.receive(["view": host.view.uuidString, "version": "1", "number": "1",
                          "operation": "open_ticket", "task_id": "t"], reply: record)
        XCTAssertEqual(board.offered, ["open_ticket"])
        XCTAssertTrue(board.asked.isEmpty)
        XCTAssertEqual(answers, [["view": host.view.uuidString, "version": "1", "number": "1", "offered": "native"]])
        XCTAssertTrue(errors.isEmpty)
    }

    func testOneDelayedReplyCarriesTheOriginalViewAndNumberAndRotatedVisit() throws {
        let page = ConfirmationPage(), host = make(page)
        defer { host.close() }
        XCTAssertThrowsError(try clear(host, project: "unknown"))
        XCTAssertTrue(page.callbacks.isEmpty)
        try clear(host, number: "2")
        XCTAssertThrowsError(try clear(host, number: "3"))
        XCTAssertTrue(answers.isEmpty)
        let resolve = try XCTUnwrap(page.callbacks.first)
        resolve(["view": "wrong", "number": "10", "visit": "new", "since": "today"])
        resolve(nil)
        XCTAssertEqual(answers, [["view": host.view.uuidString, "version": "1", "number": "2", "visit": "new", "since": "today"]])
        XCTAssertTrue(errors.isEmpty)
    }

    func testCancelledReplyCannotAnswerTheNextOfferOrSurviveRevocation() throws {
        let page = ConfirmationPage(), host = make(page)
        defer { host.close() }
        try clear(host)
        let first = try XCTUnwrap(page.callbacks.first)
        first(nil)
        try clear(host, number: "2")
        first(["visit": "late"])
        host.end("a")
        XCTAssertEqual(errors.count, 2)
        page.callbacks.last?(["visit": "late"])
        XCTAssertTrue(answers.isEmpty)
        XCTAssertEqual(errors.count, 2)
    }

    func testSwitchAndCloseBothEndWaitingOffers() throws {
        let page = ConfirmationPage(), host = make(page)
        try clear(host)
        host.follow([PageProject(id: "a", name: "Renamed")])
        try clear(host, number: "2")
        host.close()
        for reply in page.callbacks { reply(["visit": "late"]) }
        XCTAssertTrue(answers.isEmpty)
        XCTAssertEqual(errors.count, 2)
        XCTAssertThrowsError(try clear(host, number: "3"))
    }
}
