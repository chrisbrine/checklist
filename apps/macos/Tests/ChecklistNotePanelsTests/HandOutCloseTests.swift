import ChecklistNotePanels
import ChecklistOwner
import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTransport
import Foundation
import SwiftUI
import XCTest
@testable import ChecklistTestFixtures
@testable import ChecklistTestViews
@testable import ChecklistTrustedControls

/// CL-1023 (W1): the read belongs to the hand-out panel. After Close nothing begins and nothing opens,
/// any file that still arrives is discarded at once, and Stop ends a second try without closing the panel.
@MainActor
final class HandOutCloseTests: XCTestCase {
    private enum Action: CaseIterable { case quickLook, openIn, revealInFinder }

    private struct Scenario {
        let payload: Data
        let digest: String
        let trouble: FileTrouble
        let held: Record<@Sendable () -> Void>
        let fixture: OwnerFixture
    }

    func testCloseDuringHeldFirstTryEndsReadAndNeverStartsSecondTry() async throws {
        for cutFirst in [true, false] {
            for action in Action.allCases {
                let scenario = try makeScenario(faults: [], holdPermit: 1, cutHeld: cutFirst)
                try await verifyCloseWhileHeld(scenario, action: action, expectedPermits: 1, label: "first-try \(action) cut=\(cutFirst)") {
                    scenario.held.values.count == 1
                }
            }
        }
    }

    func testCloseDuringHeldSecondTryCancelsAndDiscardsArrivingFile() async throws {
        for action in Action.allCases {
            let scenario = try makeScenario(faults: [.cut], holdPermit: 2, cutHeld: false)
            try await verifyCloseWhileHeld(scenario, action: action, expectedPermits: 2, label: "second-try \(action)") {
                scenario.held.values.count == 1
            }
        }
    }

    private func verifyCloseWhileHeld(
        _ scenario: Scenario, action: Action, expectedPermits: Int, label: String,
        until ready: @escaping () -> Bool
    ) async throws {
        try await scenario.fixture.withSession { _ in
            scenario.fixture.device.permit(6)
            let recorder = RecordingHandOutPerformer()
            let model = HandOutPanelModel(intent: makeIntent(digest: scenario.digest), client: scenario.fixture.client, performer: recorder)
            let work = Task { await run(action, on: model) }
            try await waitUntil("held read (\(label))") { ready() && (expectedPermits == 1 || model.isRepeated) }

            model.releaseFile()
            scenario.held.values.first?()
            await work.value
            try await Task.sleep(for: .milliseconds(150))

            XCTAssertEqual(scenario.trouble.permits.values.count, expectedPermits, "No extra try after Close (\(label))")
            assertNothingOpened(model, recorder, payload: scenario.payload, label: label)
        }
    }

    func testNothingBeginsOrOpensAfterCloseIncludingLateAppChoice() async throws {
        let scenario = try makeScenario(faults: [], holdPermit: 0, cutHeld: false)
        try await scenario.fixture.withSession { _ in
            scenario.fixture.device.permit(6)
            let recorder = RecordingHandOutPerformer()
            let model = HandOutPanelModel(intent: makeIntent(digest: scenario.digest), client: scenario.fixture.client, performer: recorder)
            model.releaseFile()

            for action in Action.allCases {
                await run(action, on: model)
            }

            XCTAssertEqual(scenario.trouble.permits.values.count, 0, "No read may begin after Close")
            assertNothingOpened(model, recorder, payload: scenario.payload, label: "after-close")
        }
    }

    func testSecondTryOffersStopAndPanelCanReadAgainAfterwards() async throws {
        let scenario = try makeScenario(faults: [.cut], holdPermit: 2, cutHeld: false)
        try await scenario.fixture.withSession { _ in
            scenario.fixture.device.permit(8)
            let recorder = RecordingHandOutPerformer()
            let panel = HandOutPanelView(intent: makeIntent(digest: scenario.digest), client: scenario.fixture.client,
                                         entry: .native, performer: recorder) {}
            let view = HostedView(panel, size: CGSize(width: 520, height: 420))
            defer { view.close() }

            try await view.press("Quick Look")
            try await view.wait("second-try progress") {
                view.texts.contains { $0.hasPrefix("The file did not arrive the first time.") } && scenario.held.values.count == 1
            }
            XCTAssertTrue(view.isEnabled("Stop"), "Second try must offer Stop; texts=\(view.texts)")

            try await view.press("Stop")
            try await view.wait("progress ends after Stop") { !view.isEnabled("Stop") }
            scenario.held.values.first?()
            try await Task.sleep(for: .milliseconds(150))
            XCTAssertNil(view.previewFile, "Stopped read must not open Quick Look")
            XCTAssertFalse(hasTempCopy(of: scenario.payload), "Stopped read must not leave a file on disk")

            try await view.press("Quick Look")
            try await view.wait("Quick Look opens on a later press") { view.previewFile != nil }
        }
    }

    private func run(_ action: Action, on model: HandOutPanelModel) async {
        switch action {
        case .quickLook: await model.performQuickLook()
        case .openIn: await model.performOpenIn(application: URL(filePath: "/Applications/TextEdit.app"))
        case .revealInFinder: await model.performRevealInFinder()
        }
    }

    private func assertNothingOpened(_ model: HandOutPanelModel, _ recorder: RecordingHandOutPerformer, payload: Data, label: String) {
        XCTAssertFalse(model.busy, "busy must be false (\(label))")
        XCTAssertFalse(model.isRepeated, "isRepeated must be false (\(label))")
        XCTAssertFalse(model.showingQuickLook, "Quick Look must not open (\(label))")
        XCTAssertNil(model.verifiedFile, "verifiedFile must be nil (\(label))")
        XCTAssertEqual(recorder.files.values, [], "Open in must not fire (\(label))")
        XCTAssertEqual(recorder.revealed.values, [], "Show in Finder must not fire (\(label))")
        XCTAssertFalse(hasTempCopy(of: payload), "No temporary copy may remain on disk (\(label))")
    }

    private func hasTempCopy(of payload: Data) -> Bool {
        let root = FileManager.default.temporaryDirectory
        guard let dirs = try? FileManager.default.contentsOfDirectory(at: root, includingPropertiesForKeys: nil) else { return false }
        for dir in dirs {
            guard let files = try? FileManager.default.contentsOfDirectory(at: dir, includingPropertiesForKeys: nil) else { continue }
            if files.contains(where: { $0.lastPathComponent.hasPrefix("Evidence") && (try? Data(contentsOf: $0)) == payload }) {
                return true
            }
        }
        return false
    }

    private func waitUntil(_ what: String, condition: () -> Bool) async throws {
        let deadline = ContinuousClock.now + .seconds(6)
        while !condition() {
            guard ContinuousClock.now < deadline else { XCTFail("Timed out waiting for \(what)"); throw CancellationError() }
            try await Task.sleep(for: .milliseconds(15))
        }
    }

    private func makeIntent(digest: String) -> HandOutIntent {
        HandOutIntent(
            handle: TicketHandle("0123456789abcdef0123456789abcdef"),
            target: .file(DisplayedFileTarget(
                project: TicketID("p"), task: TicketID("t1"), attachment: TicketID("att-1"),
                version: TicketID("1"), digest: TicketID(digest)
            ))
        )
    }

    private struct RouteState: Sendable {
        let payload: Data
        let digest: String
        let holdID: String
        let holdPermit: Int
        let cutHeld: Bool
        let trouble: FileTrouble
        let held: Record<@Sendable () -> Void>
    }

    private func makeScenario(faults: [FileFault], holdPermit: Int, cutHeld: Bool) throws -> Scenario {
        let payload = Data("cl1023-w1-\(UUID().uuidString)".utf8)
        let digest = payload.ownerDigest
        let trouble = FileTrouble(faults, size: payload.count)
        let held = Record<@Sendable () -> Void>()
        let state = RouteState(payload: payload, digest: digest, holdID: UUID().uuidString.lowercased(),
                               holdPermit: holdPermit, cutHeld: cutHeld, trouble: trouble, held: held)
        let fixture = try OwnerFixture { request, reply, service in
            if trouble.answer(request, reply, service) { return true }
            return Self.routeFile(request, reply, service, state)
        }
        return Scenario(payload: payload, digest: digest, trouble: trouble, held: held, fixture: fixture)
    }

    private nonisolated static func routeFile(
        _ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply,
        _ service: ScriptedService, _ state: RouteState
    ) -> Bool {
        let base: [String: Any] = ["id": "att-1", "project_id": "p", "task_id": "t1", "revision": 2,
                                   "object_version": 1, "sha256": state.digest, "size": state.payload.count, "unlinked": false]
        switch request.path {
        case "/v1/queries/attachment_read":
            OwnerFixture.respond(reply, data: base.merging(["mode": "managed", "availability": "available", "name": "report.txt", "mime_type": "text/plain"]) { $1 })
        case "/v1/commands/attachment_read":
            let expiry = ISO8601DateFormatter().string(from: Date().addingTimeInterval(300))
            let url = service.origin.description + "/checklist-managed/projects/p/attachments/att-1?grant=read"
            let extra: [String: Any] = ["length": state.payload.count, "offset": 0, "eof": true, "representation": "original",
                                        "content_type": "text/plain", "read_hold_id": state.holdID,
                                        "transfer": ["url": url, "expires_at": expiry, "headers": ["x-checklist-grant": state.holdID]]]
            OwnerFixture.accept(request, using: service, reply, data: base.merging(extra) { $1 })
        case "/v1/commands/attachment_read_release":
            OwnerFixture.accept(request, using: service, reply, data: ["read_hold_id": state.holdID])
        case "/checklist-managed/projects/p/attachments/att-1":
            let hold = state.holdPermit > 0 && state.trouble.permits.values.count == state.holdPermit
            deliver(reply, state: state, hold: hold)
        default: return false
        }
        return true
    }

    private nonisolated static func deliver(_ reply: LoopbackHTTPS.Reply, state: RouteState, hold: Bool) {
        let send: @Sendable () -> Void = {
            if state.cutHeld {
                reply.start(200, headers: ["Content-Length": String(state.payload.count), "Connection": "close", "Cache-Control": "no-store"])
                reply.write(Data(count: state.payload.count / 2))
                reply.end()
            } else {
                reply.send(200, bytes: state.payload, headers: ["Content-Type": "application/octet-stream", "Cache-Control": "no-store"])
            }
        }
        if hold { state.held.add(send) } else { send() }
    }
}
