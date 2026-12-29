import Foundation
import Network
import XCTest
@testable import ChecklistIntegrations

final class LoopbackOAuthReceiverTests: XCTestCase {
    func testValidatorConstantTimeEqualsAndCallbackEvaluation() {
        XCTAssertTrue(LoopbackOAuthValidator.constantTimeEquals("abc123", "abc123"))
        XCTAssertFalse(LoopbackOAuthValidator.constantTimeEquals("abc123", "abc124"))
        XCTAssertFalse(LoopbackOAuthValidator.constantTimeEquals("abc123", "abc1234"))

        let ok = LoopbackOAuthValidator.evaluateCallback(
            target: "/cb/xyz?code=temp_1&state=good_state",
            expectedPath: "/cb/xyz",
            expectedState: "good_state"
        )
        XCTAssertEqual(ok, .success(.init(code: "temp_1", state: "good_state")))

        let badState = LoopbackOAuthValidator.evaluateCallback(
            target: "/cb/xyz?code=temp_1&state=wrong_state",
            expectedPath: "/cb/xyz",
            expectedState: "good_state"
        )
        XCTAssertEqual(badState, .failure(.stateMismatch))

        let denied = LoopbackOAuthValidator.evaluateCallback(
            target: "/cb/xyz?error=access_denied&state=good_state",
            expectedPath: "/cb/xyz",
            expectedState: "good_state"
        )
        XCTAssertEqual(denied, .failure(.canceled))

        let wrongPath = LoopbackOAuthValidator.evaluateCallback(
            target: "/other?code=temp_1&state=good_state",
            expectedPath: "/cb/xyz",
            expectedState: "good_state"
        )
        XCTAssertNil(wrongPath)
    }

    func testManifestPageEscapesSpecialCharacters() {
        let html = LoopbackOAuthValidator.manifestFormHTML(
            actionURL: URL(string: "https://github.com/settings/apps/new")!,
            manifestJSON: "{\"name\":\"Checklist <test> & \\\"app\\\"\"}",
            state: "a1b2c3d4-e5f6-7890-abcd-ef0123456789"
        )
        XCTAssertTrue(html.contains("action=\"https://github.com/settings/apps/new?state=a1b2c3d4-e5f6-7890-abcd-ef0123456789\""))
        XCTAssertTrue(html.contains("&lt;test&gt;"))
        XCTAssertTrue(html.contains("&amp;"))
        XCTAssertFalse(html.contains("<test>"))
    }

    func testDefaultReceiverStateFormatAndFullSimulatedRoundTrip() async throws {
        // Default receiver (no injected state): 256-bit CSPRNG entropy without any >=40 contiguous hex run.
        let receiver = LoopbackOAuthReceiver(timeoutSeconds: 5)
        let hexChars = receiver.state.filter(\.isHexDigit)
        XCTAssertEqual(hexChars.count, 64)
        let longestHexRun = receiver.state
            .split { !$0.isHexDigit }
            .map(\.count)
            .max() ?? 0
        XCTAssertLessThan(longestHexRun, 40)
        XCTAssertFalse(SecretShapeDetector.looksLikeSecret(receiver.state))

        let session = try await receiver.start(
            manifestActionURL: URL(string: "https://github.com/settings/apps/new")!,
            manifestJSON: #"{"name":"Checklist","url":"https://github.com/apps"}"#
        )
        let (manifestData, manifestResponse) = try await URLSession.shared.data(from: session.launchURL)
        XCTAssertEqual((manifestResponse as? HTTPURLResponse)?.statusCode, 200)
        let html = String(decoding: manifestData, as: UTF8.self)
        let marker = "action=\""
        let startIdx = try XCTUnwrap(html.range(of: marker)?.upperBound)
        let endIdx = try XCTUnwrap(html[startIdx...].firstIndex(of: "\""))
        let actionURL = try XCTUnwrap(URL(string: String(html[startIdx..<endIdx]).replacingOccurrences(of: "&amp;", with: "&")))
        let formState = URLComponents(url: actionURL, resolvingAgainstBaseURL: false)?
            .queryItems?.first(where: { $0.name == "state" })?.value
        XCTAssertEqual(formState, session.state)

        let waitTask = Task { try await receiver.waitForCallback() }
        var cbComps = URLComponents(url: session.callbackURL, resolvingAgainstBaseURL: false)!
        cbComps.queryItems = [
            URLQueryItem(name: "code", value: "gh_roundtrip_code_42"),
            URLQueryItem(name: "state", value: formState),
        ]
        let (_, cbResponse) = try await URLSession.shared.data(from: cbComps.url!)
        XCTAssertEqual((cbResponse as? HTTPURLResponse)?.statusCode, 200)
        let callback = try await waitTask.value
        XCTAssertEqual(callback.code, "gh_roundtrip_code_42")
        XCTAssertEqual(callback.state, session.state)
    }

    func testLoopbackReceiverServesManifestAndAcceptsSingleValidCallback() async throws {
        let receiver = LoopbackOAuthReceiver(timeoutSeconds: 5, state: "csrf-state-valid")
        let session = try await receiver.start(
            manifestActionURL: URL(string: "https://github.com/settings/apps/new")!,
            manifestJSON: #"{"name":"Checklist","url":"https://github.com/apps"}"#
        )
        XCTAssertEqual(session.launchURL.host, "127.0.0.1")
        XCTAssertEqual(session.callbackURL.host, "127.0.0.1")

        let (manifestData, manifestResponse) = try await URLSession.shared.data(from: session.launchURL)
        XCTAssertEqual((manifestResponse as? HTTPURLResponse)?.statusCode, 200)
        let page = String(decoding: manifestData, as: UTF8.self)
        XCTAssertTrue(page.contains("method=\"post\""))
        XCTAssertTrue(page.contains("https://github.com/login"))
        XCTAssertTrue(page.contains("name=\"manifest\""))
        XCTAssertTrue(page.contains("&quot;url&quot;:&quot;https://github.com/apps&quot;"))
        XCTAssertFalse(page.contains(".submit()"))
        let document = try XMLDocument(data: manifestData, options: .documentTidyHTML)
        let form = try XCTUnwrap(document.nodes(forXPath: "//form[@method='post']").first)
        let input = try XCTUnwrap(form.nodes(forXPath: "input[@name='manifest']/@value").first?.stringValue)
        let posted = try JSONDecoder().decode([String: String].self, from: Data(input.utf8))
        XCTAssertEqual(posted["url"], "https://github.com/apps")

        let waitTask = Task { try await receiver.waitForCallback() }
        var components = URLComponents(url: session.callbackURL, resolvingAgainstBaseURL: false)!
        components.queryItems = [
            URLQueryItem(name: "code", value: "gh_manifest_code_123"),
            URLQueryItem(name: "state", value: "csrf-state-valid"),
        ]
        let (_, cbResponse) = try await URLSession.shared.data(from: components.url!)
        XCTAssertEqual((cbResponse as? HTTPURLResponse)?.statusCode, 200)

        let callback = try await waitTask.value
        XCTAssertEqual(callback.code, "gh_manifest_code_123")
        XCTAssertEqual(callback.state, "csrf-state-valid")

        // Second wait after completion must fail cleanly.
        do {
            _ = try await receiver.waitForCallback()
            XCTFail("Expected alreadyCompleted")
        } catch let error as LoopbackOAuthError {
            XCTAssertEqual(error, .alreadyCompleted)
        }
    }

    func testLoopbackReceiverRejectsMismatchedStateAndTimesOut() async throws {
        let mismatchReceiver = LoopbackOAuthReceiver(timeoutSeconds: 5, state: "expected-state")
        let session = try await mismatchReceiver.start()
        let waitTask = Task { try await mismatchReceiver.waitForCallback() }

        var components = URLComponents(url: session.callbackURL, resolvingAgainstBaseURL: false)!
        components.queryItems = [
            URLQueryItem(name: "code", value: "code-1"),
            URLQueryItem(name: "state", value: "forged-state"),
        ]
        _ = try? await URLSession.shared.data(from: components.url!)
        do {
            _ = try await waitTask.value
            XCTFail("Expected stateMismatch")
        } catch let error as LoopbackOAuthError {
            XCTAssertEqual(error, .stateMismatch)
        }

        let timeoutReceiver = LoopbackOAuthReceiver(timeoutSeconds: 0.15, state: "timeout-state")
        _ = try await timeoutReceiver.start()
        do {
            _ = try await timeoutReceiver.waitForCallback()
            XCTFail("Expected timedOut")
        } catch let error as LoopbackOAuthError {
            XCTAssertEqual(error, .timedOut)
        }
    }

    func testMissingHomepageCannotLaunchGitHubRegistration() {
        let receiver = LoopbackOAuthReceiver()
        for body in ["{}", #"{"url":""}"#, #"{"url":"https://"}"#] {
            XCTAssertThrowsError(try receiver.updateManifestPage(
                actionURL: URL(string: "https://github.com/settings/apps/new")!, manifestJSON: body
            ))
        }
    }

    func testLoopbackReceiverRefusesNonHTTPSManifestURL() async {
        let receiver = LoopbackOAuthReceiver(timeoutSeconds: 2)
        do {
            _ = try await receiver.start(
                manifestActionURL: URL(string: "http://github.com/settings/apps/new")!,
                manifestJSON: "{}"
            )
            XCTFail("Expected invalidManifestURL")
        } catch let error as LoopbackOAuthError {
            XCTAssertEqual(error, .invalidManifestURL)
        } catch {
            XCTFail("Unexpected error: \(error)")
        }
    }

    func testWaitForCallbackRespondsImmediatelyToTaskCancellation() async throws {
        let receiver = LoopbackOAuthReceiver(timeoutSeconds: 60, state: "cancel-state")
        _ = try await receiver.start()
        let task = Task { try await receiver.waitForCallback() }
        try await Task.sleep(for: .milliseconds(25))
        let start = ContinuousClock.now
        task.cancel()
        await assertOAuthError(.canceled) { try await task.value }
        XCTAssertLessThan(ContinuousClock.now - start, .seconds(2))
    }

    func testFragmentedTCPCallbackRequestIsBufferedUntilHeaderTerminator() async throws {
        let receiver = LoopbackOAuthReceiver(timeoutSeconds: 5, state: "frag-state")
        let session = try await receiver.start()
        let port = try XCTUnwrap(session.callbackURL.port.flatMap { NWEndpoint.Port(rawValue: UInt16($0)) })
        let waitTask = Task { try await receiver.waitForCallback() }
        let conn = NWConnection(host: .ipv4(.loopback), port: port, using: .tcp)
        conn.start(queue: .global()); defer { conn.cancel() }
        for chunk in ["GET ", session.callbackURL.path, "?code=split_ok&state=frag-state", " HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"] {
            try await sendChunk(Data(chunk.utf8), on: conn); try await Task.sleep(for: .milliseconds(15))
        }
        let callback = try await waitTask.value
        XCTAssertEqual(callback, LoopbackOAuthCallback(code: "split_ok", state: "frag-state"))
    }

    func testPreCancelledTaskReturnsCanceledForStartAndWaitForCallback() async throws {
        let startReceiver = LoopbackOAuthReceiver(timeoutSeconds: 60, state: "precancel-start")
        let cancelledStart = Task<LoopbackOAuthSessionInfo, Error> {
            withUnsafeCurrentTask { $0?.cancel() }; return try await startReceiver.start()
        }
        await assertOAuthError(.canceled) { try await cancelledStart.value }

        let waitReceiver = LoopbackOAuthReceiver(timeoutSeconds: 60, state: "precancel-wait")
        _ = try await waitReceiver.start()
        let cancelledWait = Task<LoopbackOAuthCallback, Error> {
            withUnsafeCurrentTask { $0?.cancel() }; return try await waitReceiver.waitForCallback()
        }
        await assertOAuthError(.canceled) { try await cancelledWait.value }
    }

    func testReceiverDeallocatesCleanlyWithoutRetainCycleAfterStartOrEarlyCancel() async throws {
        weak var weakEarly: LoopbackOAuthReceiver?
        do {
            let early = LoopbackOAuthReceiver(timeoutSeconds: 60, state: "dealloc-early"); weakEarly = early
            let task = Task<LoopbackOAuthSessionInfo, Error> { withUnsafeCurrentTask { $0?.cancel() }; return try await early.start() }
            _ = try? await task.value
        }
        try await Task.sleep(for: .milliseconds(50))
        XCTAssertNil(weakEarly, "Pre-cancelled LoopbackOAuthReceiver must deallocate without retaining ListenerPortGate")

        weak var weakLive: LoopbackOAuthReceiver?
        do { let live = LoopbackOAuthReceiver(timeoutSeconds: 60, state: "dealloc-live"); weakLive = live; _ = try await live.start(); live.cancel() }
        let deadline = ContinuousClock.now + .seconds(2)
        while weakLive != nil, ContinuousClock.now < deadline { try await Task.sleep(for: .milliseconds(25)) }
        XCTAssertNil(weakLive, "Cancelled live LoopbackOAuthReceiver must deallocate cleanly")
    }

    private func assertOAuthError<T>(_ expected: LoopbackOAuthError, _ work: () async throws -> T) async {
        do { _ = try await work(); XCTFail("Expected \(expected)") }
        catch let error as LoopbackOAuthError { XCTAssertEqual(error, expected) }
        catch { XCTFail("Unexpected error: \(error)") }
    }

    private func sendChunk(_ data: Data, on connection: NWConnection) async throws {
        try await withCheckedThrowingContinuation { (cont: CheckedContinuation<Void, Error>) in
            connection.send(content: data, completion: .contentProcessed { error in
                if let error { cont.resume(throwing: error) } else { cont.resume() }
            })
        }
    }
}
