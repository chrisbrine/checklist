@testable import ChecklistTestFixtures
import SwiftUI
import XCTest
@testable import ChecklistMedia
@testable import ChecklistOwner
@testable import ChecklistTransport

/// CL-817: a change during a running media read never leaves the tab, the round or the list empty or stale.
@MainActor
final class MediaInterruptionTests: XCTestCase {
    /// These can change media, as can a family of a newer server or none. A changed grant hides media until it is read again.
    private let media: [String?] = ["media_round", "media_review_context", "media_review_type", "media_intake", "project",
                                    "request", "import_receipt", "family_of_a_newer_server", nil, "grant"]

    func testNoChangeEndsTheVisitDuringTheCountRead() async throws {
        let network = MediaLiveNetwork()
        try await network.open { windows in
            let window = windows[0], view = window.view
            try await view.press("Media review")
            try await view.wait("the tab") { window.choice.media == "p".opaqueID }
            network.takes.add(2)
            network.hold("/v1/workspace")
            network.send(family: "media_round")
            try await view.wait("a running count read") { network.heldReads == 1 }
            try await sendOthers(network, to: window)
            network.release()
            try await view.wait("the new count") { view.value(of: "Media review") == "1 review waits for your decision, with 2 items" }
            XCTAssertEqual(network.reads, 2, "A change that moves no take causes no read")

            network.hold("/v1/workspace")
            network.send(family: "media_round")
            try await view.wait("a running count read") { network.heldReads == 2 }
            for (index, family) in media.enumerated() {
                network.takes.add(index + 3)
                network.send(family: family)
                try await view.wait("one more read after \(family ?? "no family")") { network.heldReads == index + 3 }
                XCTAssertNotNil(window.choice.media, "\(family ?? "no family") took the owner out of Media review")
                XCTAssertTrue(family == "grant" || (view.isEnabled("Media review")))
            }
            try await endReadWithoutAChange(network, in: window)
            network.release(from: 1)
            try await view.wait("the last count") {
                view.value(of: "Media review") == "1 review waits for your decision, with \(media.count + 2) items"
            }
        }
    }

    private func sendOthers(_ network: MediaLiveNetwork, to window: LiveWindow) async throws {
        let before = window.model.invalidationID
        for project in ["p", "q"] { for family in MediaLiveNetwork.otherFamilies { network.send(family: family, project: project) } }
        network.send(family: "media_round", project: "q")
        network.send("backup_created", family: nil, project: nil)
        try await window.view.wait("the changes") { window.model.invalidationID != before }
        try await Task.sleep(for: .milliseconds(700))
    }

    /// An owner command can end every read of its project without any change on the stream.
    private func endReadWithoutAChange(_ network: MediaLiveNetwork, in window: LiveWindow) async throws {
        let before = network.heldReads
        await window.model.client?.invalidateProjections(project: "p")
        try await window.view.wait("a new read after a command") { network.heldReads > before }
    }
}
