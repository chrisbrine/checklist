@testable import ChecklistNeedsYou
@testable import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTransport

@MainActor
final class OwnerRequestSearchTests: XCTestCase {
    func testHumanRequestSearchUsesCursorWithoutReplacingGlobalCount() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            guard let query = Self.query(request) else { return false }
            if query["text"] == nil { return Self.count(query, reply) }
            guard query["text"] == "Café notes", query["limit"] == "50", query["owner_inbox_status"] == "answered"
            else { return false }
            let first = query["cursor"] == nil
            guard first || query["cursor"] == "page-two" else { return false }
            Self.result(reply, id: first ? "exact-first" : "exact-second", status: "answered",
                        total: 2, next: first ? "page-two" : nil)
            return true
        }
        try await fixture.withSession { _ in
            let model = OwnerInboxModel(windowID: UUID())
            try await model.read(using: fixture.client)
            let first = try await OwnerInboxPage.read(fixture.client, status: .answered, text: "Café notes")
            XCTAssertEqual(first.entries.map(\.id.id), ["exact-first"])
            XCTAssertEqual(first.total, 2)
            XCTAssertEqual(first.next, "page-two")
            let next = try await OwnerInboxPage.read(fixture.client, status: .answered, cursor: first.next, text: "Café notes")
            XCTAssertEqual(next.entries.map(\.id.id), ["exact-second"])
            XCTAssertNil(next.next)
            XCTAssertEqual(model.count, 9)
            XCTAssertEqual(fixture.requests("/v1/workspace").count, 3)
        }
    }

    func testBadgeFencesLateResultAndScopeRefusal() async throws {
        let held = Record<LoopbackHTTPS.Reply>(), calls = Record<String>()
        let fixture = try OwnerFixture { request, reply, _ in
            guard let query = Self.query(request) else { return false }
            switch calls.add("read") {
            case 1: held.add(reply)
            case 2: return Self.count(query, reply)
            default: reply.json(403, ["error": ["code": "SCOPE_DENIED"]])
            }
            return true
        }
        try await fixture.withSession { _ in
            let model = OwnerInboxModel(windowID: UUID())
            let previous = Task { try await model.read(using: fixture.client) }
            defer { previous.cancel() }
            let oldReply = try await Self.awaitReply(held)
            model.invalidate()
            try await model.read(using: fixture.client)
            Self.result(oldReply, id: "stale")
            try await previous.value
            XCTAssertEqual(model.count, 9)
            XCTAssertNil(model.issue)
            try await model.read(using: fixture.client)
            XCTAssertEqual(model.issue, "Access denied")
            XCTAssertFalse(model.allows("p", visible: ["p".opaqueID]))
            XCTAssertNil(model.count)
        }
    }

    func testMissingSearchRouteDoesNotChangeTheBadgeOrRetry() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            guard let query = Self.query(request) else { return false }
            switch query["text"] {
            case .none: return Self.count(query, reply)
            case "missing": reply.json(404, ["error": ["code": "NOT_FOUND"]])
            case "unsupported": reply.json(501, [:])
            default: return false
            }
            return true
        }
        try await fixture.withSession { _ in
            let model = OwnerInboxModel(windowID: UUID())
            try await model.read(using: fixture.client)
            for text in ["missing", "unsupported"] {
                do {
                    _ = try await OwnerInboxPage.read(fixture.client, status: .open, text: text)
                    XCTFail("Expected unavailable search")
                } catch let error as ClientError { XCTAssertTrue(error.isUnavailableProjection) }
                XCTAssertEqual(model.count, 9)
            }
            XCTAssertEqual(fixture.requests("/v1/workspace").count, 3)
        }
    }

    private nonisolated static func query(_ request: LoopbackHTTPS.Request) -> [String: String]? {
        guard request.method == "GET", request.path == "/v1/workspace", request.headers["authorization"] != nil,
              let items = URLComponents(string: "?" + (request.query ?? ""))?.queryItems else { return nil }
        let fields = Dictionary(uniqueKeysWithValues: items.compactMap { item in item.value.map { (item.name, $0) } })
        return fields["surface"] == "requests" ? fields : nil
    }

    private nonisolated static func count(_ query: [String: String], _ reply: LoopbackHTTPS.Reply) -> Bool {
        guard query["owner_inbox_status"] == "open", query["limit"] == "1", query["cursor"] == nil else { return false }
        OwnerFixture.respond(reply, data: ["owner_inbox": ["version": 1, "status": "open", "actionable_count": 9,
            "rows": [fixtureEntry("request", "unfiltered")], "has_more": true, "next_cursor": "count-only"]])
        return true
    }

    private nonisolated static func result(_ reply: LoopbackHTTPS.Reply, id: String, status: String = "open",
                                          total: Int = 1, next: String? = nil) {
        OwnerFixture.respond(reply, data: ["owner_inbox": ["version": 1, "status": status, "total": total,
            "actionable_count": status == "open" ? total : 0, "rows": [fixtureEntry("request", id, status: status)],
            "has_more": next != nil, "next_cursor": next as Any? ?? NSNull()]])
    }

    private static func awaitReply(_ held: Record<LoopbackHTTPS.Reply>) async throws -> LoopbackHTTPS.Reply {
        let deadline = ContinuousClock.now + .seconds(5)
        while ContinuousClock.now < deadline {
            if let reply = held.values.first { return reply }
            try await Task.sleep(for: .milliseconds(15))
        }
        throw ClientError.offline
    }
}
