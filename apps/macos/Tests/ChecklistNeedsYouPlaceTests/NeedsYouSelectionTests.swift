import SwiftUI
import XCTest
@testable import ChecklistNeedsYou
@testable import ChecklistNeedsYouPlace
@testable import ChecklistOwner
@testable import ChecklistSharedNeedsYou
@testable import ChecklistSharedWeb
@testable import ChecklistTestFixtures
@testable import ChecklistTestViews
@testable import ChecklistTransport

/// One request in each of two projects, that an agent changes, and whose reads can be held.
private final class Agent: @unchecked Sendable {
    private let lock = NSLock()
    private var now = (revision: 11, form: 7, state: "pending")
    let reads = HeldReplies()

    func change(revision: Int, form: Int = 7, state: String = "pending") { lock.withLock { now = (revision, form, state) } }

    func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        let parts = request.path.split(separator: "/").map(String.init)
        guard parts.count == 5, parts[1] == "projects", parts[3] == "requests" else { return false }
        let now = lock.withLock { self.now }
        var row = requestRow(revision: now.revision, form: now.form, withReview: false).merging(["id": parts[4], "project_id": parts[2]]) { $1 }
        row["state"] = now.state
        if now.state != "pending" { row["owner_actions"] = [String]() }
        reads.answer { [row] in OwnerFixture.respond(reply, data: ["request": row]) }
        return true
    }
}

/// The strip and the page have to show the same version of the same request, in a project that the window may read.
@MainActor
final class NeedsYouSelectionTests: XCTestCase {
    private let agent = Agent()
    private let here = NeedsYouRequest(project: PageID("p"), id: PageID("request-1")), there = NeedsYouRequest(project: PageID("q"), id: PageID("request-2"))
    private let old = NeedsYouVersions(revision: "11", form: "7"), new = NeedsYouVersions(revision: "12", form: "8")
    private var tickets: [String] = []

    private func run(_ test: (NeedsYouBridge) async throws -> Void) async throws {
        let fixture = try OwnerFixture { [agent] request, reply, _ in agent.respond(request, reply) }, name = "org.checklist.test.\(UUID())"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }
        try await fixture.withSession { _ in
            let links = NeedsYouBridge.Links(ticket: { self.tickets.append($0.id) }, project: { _ in }, sheet: { _ in })
            let bridge = NeedsYouBridge(fixture.client, visit: NeedsYouVisit(window: nil, defaults: defaults), links: links)
            bridge.keep([here.project, there.project])
            try await test(bridge)
        }
    }

    private func wait(_ what: String, line: UInt = #line, until done: () -> Bool) async throws {
        let end = ContinuousClock.now + .seconds(5)
        while !done() {
            guard ContinuousClock.now < end else { XCTFail("Timed out waiting for " + what, line: line); throw CancellationError() }
            try await Task.sleep(for: .milliseconds(10))
        }
    }

    private func assertRefused(_ bridge: NeedsYouBridge, _ versions: NeedsYouVersions, line: UInt = #line) async {
        do { try await bridge.select(here, at: versions); XCTFail("The strip came for \(versions)", line: line) } catch {}
    }

    private func write(_ text: String, _ number: Int, _ bridge: NeedsYouBridge) -> NeedsYouReceipt? {
        bridge.edit("notes", .text(text), from: .init(view: UUID(), sequence: number), seen: number)
    }

    func testAChangeBetweenTheReadOfThePageAndTheOneOfTheAppNeedsARefreshFirst() async throws {
        try await run { bridge in
            for (revision, form) in [(12, 7), (12, 8)] {
                agent.change(revision: revision, form: form)
                let asked = bridge.commands.waiting.count
                await assertRefused(bridge, old)
                XCTAssertNil(bridge.session)
                XCTAssertNil(write("too early", 0, bridge))
                XCTAssertEqual(bridge.draft, "{}")
                XCTAssertEqual(bridge.commands.waiting.dropFirst(asked).map { $0.call }, [.refresh], "The page reads the new version")
            }
            try await bridge.select(here, at: new)
            XCTAssertEqual(bridge.session?.desk.versions, new)
            XCTAssertNotNil(write("now", 0, bridge))
        }
    }

    /// Another alert about the open request brings the new form to the page. The strip comes along.
    func testANewVersionOnThePageIsTheNewVersionOnTheStripAndKeepsTheText() async throws {
        try await run { bridge in
            try await bridge.select(here, at: old)
            let desk = try XCTUnwrap(bridge.session?.desk)
            XCTAssertNotNil(write("Keep this", 0, bridge))
            agent.change(revision: 12, form: 8)
            bridge.reread()
            try await wait("the change") { desk.changed }
            await assertRefused(bridge, old)
            await assertRefused(bridge, .init(revision: "13", form: "9"))
            XCTAssertTrue(desk.changed, "Only the version on the page counts as seen")
            try await bridge.select(here, at: new)
            XCTAssertFalse(desk.changed)
            XCTAssertEqual(desk.versions, new)
            XCTAssertEqual(desk.projection.fields["notes".opaqueID]?.value.string, "Keep this")
            XCTAssertNil(bridge.ahead)
        }
    }

    /// "Show the new version" is a button of the strip.
    func testTheButtonOfTheStripBringsThePageAlong() async throws {
        try await run { bridge in
            try await bridge.select(here, at: old)
            let desk = try XCTUnwrap(bridge.session?.desk)
            agent.change(revision: 12, form: 8)
            bridge.reread()
            try await wait("the change") { desk.changed }
            try await desk.showNewVersion(revision: 12, form: 9)
            XCTAssertTrue(desk.changed)
            XCTAssertNil(bridge.ahead)
            try await desk.showNewVersion(revision: 12, form: 8)
            XCTAssertEqual(bridge.ahead, #"{"project_id":"p","request_id":"request-1"}"#)
            try await bridge.select(here, at: new)
            XCTAssertNil(bridge.ahead)
        }
    }

    /// The page asks for the strip again after a small change, and one more change arrives in the middle of that read.
    func testALiveChangeDuringASelectionDoesNotEndIt() async throws {
        try await run { bridge in
            try await bridge.select(here, at: old)
            agent.change(revision: 12)
            agent.reads.hold()
            let opening = Task { try await bridge.select(here, at: .init(revision: "12", form: "7")) }
            try await wait("the read") { agent.reads.isAsked }
            bridge.reread()
            try await Task.sleep(for: .milliseconds(100))
            agent.reads.goOn()
            try await opening.value
            XCTAssertEqual(bridge.session?.desk.versions?.revision, "12")
            XCTAssertNotNil(write("goes on", 0, bridge))
        }
    }

    func testAProjectThatLeavesDuringTheReadNeverGetsAStripOrADraft() async throws {
        try await run { bridge in
            agent.reads.hold()
            let opening = Task { try await bridge.select(there, at: old) }
            try await wait("the read") { agent.reads.isAsked }
            bridge.keep([here.project])
            agent.reads.goOn()
            do { try await opening.value; XCTFail("The project is gone") } catch {}
            XCTAssertNil(bridge.session)
            XCTAssertNil(bridge.presentation)
            XCTAssertEqual(bridge.draft, "{}")
            XCTAssertNil(write("lost", 0, bridge))
            try await bridge.select(here, at: old)
            XCTAssertNotNil(write("still works", 0, bridge))
        }
    }

    func testTheStripOfAnotherRequestGoesAtOnceAndForeignDraftsAreNotTold() async throws {
        try await run { bridge in
            try await bridge.select(there, at: old)
            XCTAssertNotNil(write("A draft in q", 0, bridge))
            try await bridge.session?.desk.flush()
            agent.reads.hold()
            let opening = Task { try await bridge.select(here, at: old) }
            try await wait("the read") { agent.reads.isAsked }
            XCTAssertNil(bridge.session, "The page shows another request already")
            agent.reads.goOn()
            try await opening.value
            XCTAssertTrue(bridge.draft.contains(#"{"project_id":"q","request_id":"request-2"}"#), bridge.draft)
            bridge.keep([here.project])
            XCTAssertNotNil(bridge.session)
            XCTAssertFalse(bridge.draft.contains("request-2"), bridge.draft)
        }
    }

    // MARK: - VoiceOver

    /// The strip offers only while it has buttons. In every other state the app has a place of its own.
    func testAnOfferAlwaysHasANativeButton() async throws {
        try await run { bridge in
            var done = 0
            bridge.offer("Open the ticket") { done += 1 }
            XCTAssertEqual(bridge.offered?.title, "Open the ticket", "Beside Your tickets there is no strip")
            try await bridge.select(here, at: old)
            XCTAssertNil(bridge.offered)
            let session = try XCTUnwrap(bridge.session)
            bridge.offer("Open the ticket") { done += 1 }
            XCTAssertNil(bridge.offered)
            XCTAssertEqual(session.offered, "Open the ticket")
            for state in ["answered", "canceled"] {
                agent.change(revision: 12, state: state)
                try await bridge.select(here, at: .init(revision: "12", form: "7"))
                XCTAssertEqual(bridge.session?.takesOffers, false, state)
                bridge.offer("Open the project") { done += 1 }
                XCTAssertEqual(bridge.offered?.title, "Open the project", "\(state): the strip has no buttons")
            }
            bridge.offered?.action()
            XCTAssertEqual(done, 1)
            bridge.deselect()
            XCTAssertNil(bridge.offered)
        }
    }

    func testAheadPollerCapsAttemptsAndStopsWhenInactiveOrCleared() async {
        var sent: [String] = []
        var sleeps: [Duration] = []
        await NeedsYouAheadPoller.run(
            call: #"{"project_id":"p","request_id":"r1"}"#,
            isCurrent: { true },
            ask: { sent.append($0) },
            sleep: { sleeps.append($0) }
        )
        XCTAssertEqual(sent.count, NeedsYouAheadPoller.maxAttempts)
        XCTAssertEqual(sleeps.count, NeedsYouAheadPoller.maxAttempts - 1)
        XCTAssertEqual(sleeps.first, .milliseconds(400))
        XCTAssertEqual(sleeps.last, .milliseconds(3_200))

        var earlySent = 0
        await NeedsYouAheadPoller.run(
            call: #"{"project_id":"p","request_id":"r1"}"#,
            isCurrent: { earlySent < 2 },
            ask: { _ in earlySent += 1 },
            sleep: { _ in }
        )
        XCTAssertEqual(earlySent, 2)
    }

    func testTheNativeButtonOfAnOfferCanBePressedAndRefused() async throws {
        for (button, wanted) in [("Open the ticket", ["done", "closed"]), ("Not now", ["closed"])] {
            var heard: [String] = []
            let view = HostedView(NeedsYouOfferBar(NeedsYouOffer(title: "Open the ticket") { heard.append("done") }) { heard.append("closed") },
                                  size: CGSize(width: 500, height: 80))
            try await view.press(button)
            try await view.wait("the press") { !heard.isEmpty }
            XCTAssertEqual(heard.sorted(), wanted.sorted())
            view.close()
        }
    }
}
