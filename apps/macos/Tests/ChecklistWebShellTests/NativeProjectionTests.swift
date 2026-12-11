import Foundation
import XCTest
@testable import ChecklistTransport
@testable import ChecklistWebBridge

/// The closed browser read set and its raw, pre-decode selector checks before the shell forwards a read to
/// the native `/v1/owner/web` browser projections.
final class NativeProjectionTests: XCTestCase {
    private let project = "p1_70726f6a2e61"
    private let owner = ["v1", "owner", "web", "v1"]

    private func item(_ name: String, _ value: String) -> URLQueryItem { URLQueryItem(name: name, value: value) }

    private func assertRefused(_ path: String, _ status: Int, code: String? = nil, line: UInt = #line) {
        XCTAssertThrowsError(try NativeProjection.route(path), path, line: line) {
            XCTAssertEqual(($0 as? BridgeHTTPFailure)?.reply, .refusal(status, code: code), path, line: line)
        }
    }

    func testEveryBrowserReadMapsToTheOwnerWebProjectionWithItsExactQuery() throws {
        let cases: [(String, [String], [URLQueryItem])] = [
            ("/v1/workspace/bootstrap", ["workspace", "bootstrap"], []),
            ("/v1/projects", ["projects"], []),
            ("/v1/tickets?limit=50&cursor=Ab-_", ["tickets"], [item("limit", "50"), item("cursor", "Ab-_")]),
            ("/v1/projects/\(project)/tickets?text=a+b%20c", ["projects", project, "tickets"], [item("text", "a b c")]),
            ("/v1/projects/\(project)/triages?triage_id=T%201", ["projects", project, "triages"], [item("triage_id", "T 1")]),
            ("/v1/projects/\(project)/epics", ["projects", project, "epics"], []),
            ("/v1/projects/\(project)", ["projects", project], []),
            ("/v1/projects/\(project)/policy", ["projects", project, "policy"], []),
            ("/v1/projects/\(project)/taxonomy", ["projects", project, "taxonomy"], []),
            ("/v1/projects/\(project)/tickets/CL-1", ["projects", project, "tickets", "CL-1"], []),
            ("/v1/projects/\(project)/tickets/CL%201/attempts", ["projects", project, "tickets", "CL 1", "attempts"], []),
            ("/v1/projects/\(project)/tickets/t/review", ["projects", project, "tickets", "t", "review"], []),
            ("/v1/projects/\(project)/tickets/t/relations", ["projects", project, "tickets", "t", "relations"], []),
            ("/v1/projects/\(project)/tickets/caf%C3%A9/attachments", ["projects", project, "tickets", "café", "attachments"], []),
            ("/v1/projects/\(project)/history?task_id=t", ["projects", project, "history"], [item("task_id", "t")]),
            ("/v1/workspace?surface=requests&project_id=\(project)", ["workspace"],
             [item("surface", "requests"), item("project_id", project)]),
            ("/v1/projects/\(project)/requests/r.1", ["projects", project, "requests", "r.1"], []),
            ("/v1/agents?project_id=\(project)&machine_id=m", ["agents"], [item("project_id", project), item("machine_id", "m")]),
            ("/v1/agents/roster?project_id=\(project)", ["agents", "roster"], [item("project_id", project)]),
            ("/v1/agents/s%201/received?project_id=\(project)", ["agents", "s 1", "received"], [item("project_id", project)]),
        ]
        XCTAssertEqual(Set(cases.map { $0.1.map { $0 == project ? "{p}" : $0 } }).count, 20, "all 20 browser read surfaces")
        for (path, segments, query) in cases {
            let route = try NativeProjection.route(path)
            XCTAssertEqual(route.path, owner + segments, path)
            XCTAssertEqual(route.arguments, query, path)
            XCTAssertFalse(route.plainText, path)
        }
        let text = try NativeProjection.route("/v1/agents/s/received?project_id=\(project)&message_id=m1")
        XCTAssertEqual(text, .init(path: owner + ["agents", "s", "received"],
                                   arguments: [item("project_id", project), item("message_id", "m1")], plainText: true))
    }

    func testProjectSelectorsAreCheckedRawBeforeAnyDecoding() {
        for path in ["/v1/projects/%701_61/tickets", "/v1/projects/p1_%36%31/tickets", "/v1/projects/P1_61/tickets",
                     "/v1/projects/p1_4A/tickets", "/v1/projects/proj/tickets", "/v1/projects/raw/tickets",
                     "/v1/projects/p1_/tickets", "/v1/projects/p1_7/tickets", "/v1/projects/p1_ff/tickets",
                     "/v1/projects/p1_\(String(repeating: "61", count: 513))/tickets"] {
            assertRefused(path, 404)
        }
        XCTAssertNoThrow(try NativeProjection.route("/v1/projects/p1_\(String(repeating: "61", count: 512))/tickets"))
        for query in ["project_id=%701_61", "project_id=p1_%36%31", "project_id=proj", "project_id=p1_6", "project_id="] {
            assertRefused("/v1/agents?\(query)", 400, code: "INVALID_INPUT")
            assertRefused("/v1/workspace?surface=requests&\(query)", 400, code: "INVALID_INPUT")
        }
    }

    func testUnknownNativeOnlyAndMalformedReadsAreRefused() {
        for path in ["/v1/commands/abc", "/v1/service", "/v1/events", "/v1/projects/\(project)/icon/lease", "/v2/projects",
                     "/v1/", "/v1//projects", "/v1/projects/", "/v1/projects/\(project)/tickets/", "/v1/projects/./tickets",
                     "/v1/projects/\(project)/tickets/..", "/v1/projects/\(project)/tickets/.", "/v1/projects#x",
                     "/v1/projects/\(project)/tickets/a%2Fb", "/v1/projects/\(project)/tickets/a%2fb",
                     "/v1/projects/\(project)/tickets/%2E%2E", "/v1/projects/\(project)/tickets/a%41",
                     "/v1/projects/\(project)/tickets/a%c3%a9", "/v1/projects/\(project)/tickets/t/unknown",
                     "/v1/projects/\(project)/requests", "/v1/agents/s", "/v1/agents/s/sent", "/v1/projects/\(project)/x",
                     "/v1/projects/\(project)/tickets/a\u{7}b", "projects"] {
            assertRefused(path, 404)
        }
        for query in ["/v1/tickets?", "/v1/tickets?limit", "/v1/tickets?=1", "/v1/tickets?Limit=1",
                      "/v1/tickets?text=%ZZ", "/v1/tickets?text=%07"] {
            assertRefused(query, 400, code: "INVALID_INPUT")
        }
    }

    func testPercentEncodedPlusSurvivesBridgeDecodeAndNativeQueryEncoding() throws {
        let route = try NativeProjection.route("/v1/tickets?text=C%2B%2B+guide")
        XCTAssertEqual(route.arguments, [item("text", "C++ guide")])
        let http = HTTPS(origin: try ServerOrigin("https://checklist.example"))
        let request = try http.request("GET", route.path, query: route.arguments)
        XCTAssertEqual(request.url?.query, "text=C%2B%2B%20guide")
    }

    func testCanonicalSelectorsNameRawProjectIDs() {
        XCTAssertEqual(NativeProjection.projectID(selector: project), "proj.a")
        XCTAssertEqual(NativeProjection.projectID(selector: "p1_436166c3a920e29895"), "Café ☕")
        XCTAssertEqual(NativeProjection.projectID(selector: "p1_2f"), "/")
        for invalid in ["p1_", "p1_7", "p1_7G", "p1_70ZZ", "p1_4A", "p1_ff", "p1_07", "proj.a", "p2_70"] {
            XCTAssertNil(NativeProjection.projectID(selector: invalid), invalid)
        }
    }
}
