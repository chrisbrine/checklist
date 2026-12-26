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
            model.setOpen(true)
            model.select(.answered)
            model.search("  Café notes  ")
            try await model.read(using: fixture.client)
            XCTAssertEqual(model.entries.map(\.id.id), ["exact-first"])
            XCTAssertEqual(model.matches, 2)
            XCTAssertEqual(model.count, 9)
            XCTAssertEqual(model.next, "page-two")
            try await model.read(using: fixture.client, more: true)
            XCTAssertEqual(model.entries.map(\.id.id), ["exact-first", "exact-second"])
            XCTAssertEqual(model.count, 9)
            XCTAssertNil(model.next)
            XCTAssertNil(model.issue)
            XCTAssertEqual(fixture.requests("/v1/workspace").count, 3)
        }
    }

    func testHumanRequestSearchFencesLateResultAndScopeRefusal() async throws {
        let held = Record<LoopbackHTTPS.Reply>()
        let fixture = try OwnerFixture { request, reply, _ in
            guard let query = Self.query(request) else { return false }
            switch query["text"] {
            case .none: return Self.count(query, reply)
            case "old": held.add(reply)
            case "current": Self.result(reply, id: "exact-current")
            case "denied": reply.json(403, ["error": ["code": "SCOPE_DENIED"]])
            default: return false
            }
            return true
        }
        try await fixture.withSession { _ in
            let model = OwnerInboxModel(windowID: UUID())
            model.setOpen(true)
            model.search("old")
            let previous = Task { try await model.read(using: fixture.client) }
            defer { previous.cancel() }
            let oldReply = try await Self.awaitReply(held)
            model.search("current")
            try await model.read(using: fixture.client)
            Self.result(oldReply, id: "stale")
            try await previous.value
            XCTAssertEqual(model.entries.map(\.id.id), ["exact-current"])
            XCTAssertNil(model.issue)
            model.search("denied")
            try await model.read(using: fixture.client)
            XCTAssertEqual(model.entries, [])
            XCTAssertEqual(model.issue, "Access denied")
            XCTAssertTrue(model.scopeRefused)
            XCTAssertNil(model.count)
            XCTAssertEqual(fixture.requests("/v1/workspace").count, 4)
        }
    }

    func testHumanRequestSearchMissingRouteIsEmptyWithoutRetry() async throws {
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
            model.setOpen(true)
            for text in ["missing", "unsupported"] {
                model.search(text)
                try await model.read(using: fixture.client)
                XCTAssertEqual(model.entries, [])
                XCTAssertNil(model.issue)
                XCTAssertNil(model.next)
                XCTAssertEqual(model.count, 9)
                XCTAssertFalse(model.loading)
            }
            XCTAssertEqual(fixture.requests("/v1/workspace").count, 4)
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
