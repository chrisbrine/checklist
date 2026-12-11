import Foundation
import XCTest
@testable import ChecklistWebBridge

/// A scripted backend that records calls and answers reads, writes and event streams.
private actor ScriptedBackend: WebBridgeBackend {
    var reads: [String] = []
    var writes: [BridgeWrite] = []
    var bootstrapped = 0
    var readReply = BridgeReply.json(#"{"data":{}}"#)
    var writeFailure: Error?

    func failWrites(with error: Error) { writeFailure = error }

    func bootstrap() async throws { bootstrapped += 1 }

    func read(path: String) async throws -> BridgeReply {
        reads.append(path)
        return readReply
    }

    func write(_ command: BridgeWrite) async throws -> BridgeReply {
        writes.append(command)
        if let writeFailure { throw writeFailure }
        return .json(#"{"command_id":"\#(command.commandID)"}"#)
    }

    func events(cursor: String?, frame: @escaping @Sendable (BridgeFrame) async -> Void) async throws {
        await frame(BridgeFrame(type: "ready", cursor: cursor ?? "c1"))
        await frame(BridgeFrame(type: "change", cursor: "c2", data: #"{"a":1}"#))
        try await Task.sleep(for: .seconds(60))
    }
}

/// Messages the router posted to the page, in order.
private actor Page {
    var messages: [[String: any Sendable]] = []
    func post(_ message: [String: any Sendable]) { messages.append(message) }
}

final class WebBridgeRouterTests: XCTestCase {
    private let command = "1000000a-0000-4000-8000-00000000000b"

    private func router() -> (WebBridgeRouter, ScriptedBackend, Page) {
        let backend = ScriptedBackend()
        let page = Page()
        return (WebBridgeRouter(backend: backend) { await page.post($0) }, backend, page)
    }

    private func request(_ fields: [String: Any]) throws -> BridgeRequest {
        try BridgeRequest(message: fields)
    }

    func testDecodesOnlyTheClosedRequestVocabulary() throws {
        let write: [String: Any] = ["id": "m1", "kind": "write", "method": "message_send", "project_id": "p",
                                    "args": ["task_id": "t", "body": "hi"], "command_id": command]
        let decoded = try request(write)
        XCTAssertEqual(decoded.write?.method, .messageSend)
        XCTAssertEqual(String(decoding: decoded.write?.arguments ?? Data(), as: UTF8.self), #"{"body":"hi","task_id":"t"}"#)
        let malformed: [[String: Any]] = [
            ["id": "m1", "kind": "delete"], ["kind": "read", "path": "/v1/projects"], ["id": "m 1", "kind": "bootstrap"],
            ["id": "m1", "kind": "read"], ["id": "m1", "kind": "read", "path": "https://evil.example/v1/projects"],
            ["id": "m1", "kind": "read", "path": "/v1/../mcp"], ["id": "m1", "kind": "read", "path": "/mcp"],
            ["id": "m1", "kind": "read", "path": "//evil/v1/x"], ["id": "m1", "kind": "eventsStop"],
            write.merging(["method": "task_create"]) { $1 }, write.merging(["command_id": "not-a-uuid"]) { $1 },
            write.merging(["command_id": command.uppercased()]) { $1 },
            write.merging(["command_id": "00000000-0000-0000-0000-000000000000"]) { $1 },
            write.merging(["args": "text"]) { $1 },
        ]
        for fields in malformed { XCTAssertThrowsError(try request(fields), "\(fields)") }
        XCTAssertThrowsError(try BridgeRequest(message: "not a dictionary"))
    }

    func testRoutesBootstrapReadAndWriteReplies() async throws {
        let (router, backend, page) = router()
        await router.receive(try request(["id": "m1", "kind": "bootstrap"]))
        await router.receive(try request(["id": "m2", "kind": "read", "path": "/v1/projects/p1_70/tickets?limit=25"]))
        await router.receive(try request(["id": "m3", "kind": "write", "method": "human_request_snooze", "project_id": "p",
                                          "args": ["request_id": "r", "expected_revision": 2, "form_revision": 1, "snoozed": true],
                                          "command_id": command]))
        let messages = await page.messages
        XCTAssertEqual(messages.compactMap { $0["id"] as? String }, ["m1", "m2", "m3"])
        XCTAssertEqual(messages.compactMap { $0["status"] as? Int }, [200, 200, 200])
        XCTAssertEqual(messages[1]["contentType"] as? String, "application/json")
        XCTAssertEqual(messages[2]["body"] as? String, #"{"command_id":"\#(command)"}"#)
        let reads = await backend.reads
        let writes = await backend.writes
        let bootstrapped = await backend.bootstrapped
        XCTAssertEqual(reads, ["/v1/projects/p1_70/tickets?limit=25"])
        XCTAssertEqual(writes.map(\.method), [.humanRequestSnooze])
        XCTAssertEqual(writes.first?.commandID, command)
        XCTAssertEqual(bootstrapped, 1)
        for message in messages { XCTAssertNil(message["token"]); XCTAssertNil(message["signature"]) }
    }

    func testRelaysDefiniteRefusalsAndReportsAmbiguousFailuresAsNetworkErrors() async throws {
        let (router, backend, page) = router()
        let write: [String: Any] = ["id": "m1", "kind": "write", "method": "human_request_cancel", "project_id": "p",
                                    "args": ["request_id": "r"], "command_id": command]
        await backend.failWrites(with: BridgeHTTPFailure(status: 409, code: "REQUEST_CHANGED"))
        await router.receive(try request(write))
        await backend.failWrites(with: BridgeUnavailable())
        await router.receive(try request(write.merging(["id": "m2"]) { $1 }))
        await backend.failWrites(with: BridgeHTTPFailure(status: 401, code: "not valid"))
        await router.receive(try request(write.merging(["id": "m3"]) { $1 }))
        let messages = await page.messages
        XCTAssertEqual(messages[0]["status"] as? Int, 409)
        XCTAssertEqual(messages[0]["body"] as? String, #"{"error":{"code":"REQUEST_CHANGED"}}"#)
        XCTAssertEqual(messages[1]["error"] as? String, "unavailable")
        XCTAssertNil(messages[1]["status"])
        XCTAssertEqual(messages[2]["status"] as? Int, 401)
        XCTAssertNil(messages[2]["body"], "an unsafe code is never echoed")
    }

    func testStreamsEventFramesAndStopsOnRequest() async throws {
        let (router, _, page) = router()
        await router.receive(try request(["id": "s1", "kind": "eventsStart", "cursor": "c0"]))
        for _ in 0..<100 where await page.messages.count < 3 { try await Task.sleep(for: .milliseconds(10)) }
        var messages = await page.messages
        XCTAssertEqual(messages.first?["status"] as? Int, 200)
        let frames = messages.dropFirst().compactMap { $0["frame"] as? [String: any Sendable] }
        XCTAssertEqual(frames.compactMap { $0["type"] as? String }, ["ready", "change"])
        XCTAssertEqual(frames.compactMap { $0["cursor"] as? String }, ["c0", "c2"])
        XCTAssertEqual(frames.last?["data"] as? String, #"{"a":1}"#)
        let open = await router.openStreams
        XCTAssertEqual(open, 1)
        await router.receive(try request(["id": "m9", "kind": "eventsStop", "stream": "s1"]))
        for _ in 0..<100 where await page.messages.last?["kind"] as? String != "eventsEnd" {
            try await Task.sleep(for: .milliseconds(10))
        }
        messages = await page.messages
        XCTAssertEqual(messages.last?["kind"] as? String, "eventsEnd")
        let closed = await router.openStreams
        XCTAssertEqual(closed, 0)
    }

    func testRefusalReplyKeepsTheExactScopedCapabilityBody() {
        XCTAssertEqual(BridgeReply.refusal(403, code: "CAPABILITY_FORBIDDEN").body, #"{"error":{"code":"CAPABILITY_FORBIDDEN"}}"#)
        XCTAssertNil(BridgeReply.refusal(403, code: nil).body)
        XCTAssertNil(BridgeReply.refusal(403, code: #"X"}"#).body)
    }
}
