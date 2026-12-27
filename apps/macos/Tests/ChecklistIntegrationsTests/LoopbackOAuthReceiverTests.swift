import Foundation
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

    func testManifestAutoPostHTMLEscapesSpecialCharacters() {
        let html = LoopbackOAuthValidator.manifestAutoPostHTML(
            actionURL: URL(string: "https://github.com/settings/apps/new")!,
            manifestJSON: "{\"name\":\"Checklist <test> & \\\"app\\\"\"}"
        )
        XCTAssertTrue(html.contains("action=\"https://github.com/settings/apps/new\""))
        XCTAssertTrue(html.contains("&lt;test&gt;"))
        XCTAssertTrue(html.contains("&amp;"))
        XCTAssertFalse(html.contains("<test>"))
    }

    func testLoopbackReceiverServesManifestAndAcceptsSingleValidCallback() async throws {
        let receiver = LoopbackOAuthReceiver(timeoutSeconds: 5, state: "csrf-state-valid")
        let session = try await receiver.start(
            manifestActionURL: URL(string: "https://github.com/settings/apps/new")!,
            manifestJSON: "{\"name\":\"Checklist\"}"
        )
        XCTAssertEqual(session.launchURL.host, "127.0.0.1")
        XCTAssertEqual(session.callbackURL.host, "127.0.0.1")

        let (manifestData, manifestResponse) = try await URLSession.shared.data(from: session.launchURL)
        XCTAssertEqual((manifestResponse as? HTTPURLResponse)?.statusCode, 200)
        XCTAssertTrue(String(decoding: manifestData, as: UTF8.self).contains("method=\"post\""))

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
}
