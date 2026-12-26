@testable import ChecklistTestFixtures
import SwiftUI
import XCTest
@testable import ChecklistApp
@testable import ChecklistOwner
@testable import ChecklistTransport

/// CL-817: each change that can move a waiting take reads the count once, and no other change reads it.
@MainActor
final class MediaCountTests: XCTestCase {
    func testOtherChangesReadNothingAndABurstReadsOnce() async throws {
        let network = MediaLiveNetwork()
        try await network.open { windows in
            XCTAssertEqual(network.reads, 1)
            for family in MediaLiveNetwork.otherFamilies { network.send(family: family) }
            network.send(family: "media_round", project: "q")
            try await processed(windows[0])
            try await Task.sleep(for: .milliseconds(2_300))
            XCTAssertEqual(network.reads, 1, "Media reads after 27 changes that move no take")
            network.takes.add(5)
            for _ in 0..<4 {
                network.send(family: "media_round")
                try await processed(windows[0])
            }
            try await assertCount(5, in: windows)
            try await Task.sleep(for: .milliseconds(2_300))
            XCTAssertEqual(network.reads, 2, "Media reads after four changes in a row")
        }
    }

    /// Changes that follow each other within half a second, and changes that do not.
    func testSteadyChangesReadEveryTwoSeconds() async throws {
        let network = MediaLiveNetwork()
        try await network.open { windows in
            for spacing in [300, 600] {
                let before = network.reads
                for step in 0..<(6_000 / spacing) {
                    network.takes.add(spacing / 100 + step)
                    network.send(family: "media_round")
                    try await Task.sleep(for: .milliseconds(spacing))
                }
                let reads = network.reads - before
                XCTAssertTrue((2...4).contains(reads), "\(reads) reads in six seconds, a change every \(spacing) ms")
            }
            try await assertCount(15, in: windows)
        }
    }

    func testEveryWindowFollowsEachChangeOnce() async throws {
        let changes: [(kind: String, family: String?)] = [
            ("media_round_publish", "media_round"), ("media_decide", "media_round"), ("media_decision_withdraw", "media_round"),
            ("human_request_created", "request"), ("grant_updated", "grant"), ("updated", "family_of_a_newer_server"), ("updated", nil),
        ]
        let network = MediaLiveNetwork()
        try await network.open(windows: 2) { windows in
            for (step, change) in changes.enumerated() {
                network.takes.add(step + 2)
                network.send(change.kind, family: change.family)
                try await assertCount(step + 2, in: windows)
                XCTAssertEqual(network.reads, 2 * (step + 2), "\(change)")
            }
        }
    }

    func testAReconnectAndAStreamResetReadOnce() async throws {
        let network = MediaLiveNetwork()
        try await network.open { windows in
            for (count, interrupt) in [(2, { $0.write(ActivityFrame.reset) }), (3, { $0.end() })] as [(Int, (LoopbackHTTPS.Reply) -> Void)] {
                network.takes.add(count)
                interrupt(try XCTUnwrap(network.streams.values.last))
                try await assertCount(count, in: windows)
                try await Task.sleep(for: .milliseconds(2_300))
                XCTAssertEqual(network.reads, count)
            }
        }
    }

    func testAnyChangeRepeatsAFailedRead() async throws {
        let network = MediaLiveNetwork()
        network.takes.add(-1)
        try await network.open { windows in
            network.takes.add(4)
            network.send(family: "task")
            try await assertCount(4, in: windows)
        }
    }

    private func assertCount(_ count: Int, in windows: [LiveWindow]) async throws {
        for view in windows.map(\.view) {
            let summary = "1 review waits for your decision" + (count > 1 ? ", with \(count) items" : "")
            try await view.wait("\(count) waiting items") { view.value(of: "Media review") == summary }
        }
    }

    private func processed(_ window: LiveWindow) async throws {
        let before = window.model.invalidationID
        try await window.view.wait("the change") { window.model.invalidationID != before }
    }
}
