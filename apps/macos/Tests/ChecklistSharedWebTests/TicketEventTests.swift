import ChecklistTransport
import WebKit
import XCTest
@testable import ChecklistSharedWeb

@MainActor
final class TicketEventTests: XCTestCase {
    private func event(_ project: String, _ family: String, _ id: String?) throws -> ResourceInvalidation {
        var fields = ["project_id": project, "event_id": "private", "entity_kind": family, "kind": "updated"]
        fields["entity_id"] = id
        return try JSONDecoder().decode(ResourceInvalidation.self, from: JSONEncoder().encode(fields))
    }

    func testTicketHintsStayWithTheGrantedProject() async throws {
        let scope = PageScope([PageProject(id: "a", name: "A"), PageProject(id: "b", name: "B")])
        let stream = DesktopStream(scope: scope) { _ in ["tickets", "triages", "epics", "history"] }
        var frames: [Wire] = []
        stream.send = { frames.append($0) }
        try stream.subscribe(after: "view_0")
        stream.receive(try [event("a", "task", "49"), event("b", "ticket", "49"), event("c", "task", "49")], reset: false)
        XCTAssertTrue(scope.end("a"))
        stream.receive([try event("a", "task", "50")], reset: false)
        let mapped = try await WKWebView().callAsyncJavaScript("""
            \(DesktopAdapter.change)
            return frames.map(change);
            """, arguments: ["frames": frames], contentWorld: .page)
        let changes = try XCTUnwrap(mapped as? [[String: Any]])
        XCTAssertEqual(changes.compactMap { $0["project_id"] as? String }, ["a", "b"])
        for change in changes {
            XCTAssertEqual(Set(change.keys), ["project_id", "projection", "projections", "tickets"])
            XCTAssertEqual(change["projection"] as? String, "tickets")
            XCTAssertEqual(change["tickets"] as? [[String: String]], [["id": "49"]])
        }
    }

    func testUnusableHintsKeepTheProjectInvalidation() async throws {
        let mapped = try await WKWebView().callAsyncJavaScript("""
            \(DesktopAdapter.change)
            const task = {project:"a", kind:"task", classes:["tickets"]};
            const invalid = [null, undefined, "*", "", "a,b", "a\\nb", "界".repeat(171)];
            const changes = invalid.map(id => change({...task, id}));
            changes.push(change({...task, kind:"attachment", id:"49"}));
            changes.push(change({...task, classes:["history"], id:"49"}));
            return changes;
            """, contentWorld: .page)
        let changes = try XCTUnwrap(mapped as? [[String: String]])
        XCTAssertEqual(changes.count, 9)
        XCTAssertEqual(changes.last, ["project_id": "a", "projection": "history"])
        for change in changes.dropLast() { XCTAssertEqual(change, ["project_id": "a", "projection": "tickets"]) }
    }
}
