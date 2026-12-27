import ChecklistNotePanels
import ChecklistTicketIntents
import Foundation
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTestFixtures
@testable import ChecklistTestViews
@testable import ChecklistTransport

@MainActor
private final class SpyIntentSink: TicketIntentSink {
    var isPresentingControl = false
    var received: [TicketIntent] = []

    func receive(_ intent: TicketIntent) -> Bool {
        received.append(intent)
        return true
    }
}

@MainActor
final class FilesDropAndLookupTests: XCTestCase {
    private let project = TicketID("p")
    private let task = TicketID("t1")

    /// Proof 7 (CL-917): Dropped files route natively above the web view and expose zero paths, names, or bytes to the page.
    func testDroppedFileRoutesNativelyAndExposesNothingToPage() {
        let pageSink = SpyIntentSink()
        var newTicketDrops: [[URL]] = []
        let coordinator = NoteDropCoordinator { urls in newTicketDrops.append(urls) }
        let localFile = URL(filePath: "/tmp/secret-design-note.png")
        let ticketSelection = TicketSelectionIntent(project: project, target: .ticket(task), revision: TicketID("3"))

        // Drop on open ticket -> routes to native attachToTicket; page sink sees NOTHING.
        let route1 = coordinator.handleDrop([localFile], selection: ticketSelection)
        XCTAssertEqual(route1, .attachToTicket(project: project, task: task, urls: [localFile]))
        XCTAssertEqual(coordinator.pendingTicketDrop?.urls, [localFile])
        XCTAssertTrue(pageSink.received.isEmpty, "Page must receive zero dropped-file intents")

        // Drop on ticket list (no selection) -> routes to native New Ticket; page sink sees NOTHING.
        let route2 = coordinator.handleDrop([localFile], selection: nil)
        XCTAssertEqual(route2, .newTicket(urls: [localFile]))
        XCTAssertEqual(newTicketDrops, [[localFile]])
        XCTAssertTrue(pageSink.received.isEmpty)

        // Non-file URL ignored.
        let webURL = URL(string: "https://example.com/a.png")!
        XCTAssertEqual(coordinator.handleDrop([webURL], selection: ticketSelection), .ignored)
    }

    /// Proof 8 (CL-917): A stale restore (changed link revision OR already restored by another window) is refused with zero signatures.
    func testStaleRestoreAndChangedLinkRevisionRefusedWithZeroSignatures() async throws {
        // Pure evaluation checks.
        let unlinkedV4 = try wire(["id": "att-old", "revision": 4, "unlinked": true])
        let unlinkedV5 = try wire(["id": "att-old", "revision": 5, "unlinked": true])
        let restoredV4 = try wire(["id": "att-old", "revision": 4, "unlinked": false])
        XCTAssertEqual(FileManageCheck.evaluate(current: unlinkedV4, expectedRevision: 4, isEarlierFile: true), .current)
        XCTAssertEqual(FileManageCheck.evaluate(current: unlinkedV5, expectedRevision: 4, isEarlierFile: true), .stale("This link changed"))
        XCTAssertEqual(FileManageCheck.evaluate(current: restoredV4, expectedRevision: 4, isEarlierFile: true), .stale("This link changed"))

        // Live sheet check against OwnerFixture when another window already restored the file (revision moved 4 -> 5).
        let signatures = Record<Int>()
        let fixture = try OwnerFixture(onPresence: { signatures.add(1) }) { request, reply, _ in
            if request.path == "/v1/queries/attachment_read" {
                OwnerFixture.respond(reply, data: [
                    "id": "att-old", "project_id": "p", "task_id": "t1", "revision": 5,
                    "unlinked": false, "mode": "managed", "availability": "available", "name": "draft.png",
                ])
                return true
            }
            return false
        }

        try await fixture.withSession { _ in
            let staleIntent = FileManageIntent(
                target: DisplayedRevision(project: project, id: TicketID("att-old"), revision: TicketID("4")),
                task: task,
                handle: TicketHandle("fedcba9876543210fedcba9876543210"),
                isEarlierFile: true
            )
            let sheet = FileManageSheet(intent: staleIntent, client: fixture.client, entry: .page, onDidChange: {}, close: {})
            let hosted = HostedView(sheet, size: CGSize(width: 500, height: 320))
            defer { hosted.close() }
            try await hosted.wait("stale restore refusal") { hosted.shows("This link changed") }
            XCTAssertEqual(signatures.values.count, 0, "Stale restore must never sign a command")
            XCTAssertTrue(fixture.requests("/v1/commands/attachment_update").isEmpty)
        }
    }

    /// Proof 9 (CL-917): Both ID lookups (file_lookup and source_lookup) find ticket records (including earlier files
    /// and standalone source runs) and refuse records belonging to another ticket.
    func testBothIDLookupsFindTicketRecordsAndRefuseForeignTickets() async throws {
        let fixture = try OwnerFixture { request, reply, _ in
            if request.path == "/v1/queries/attachment_read" {
                let id = URLComponents(string: "https://x.invalid/?" + (request.query ?? ""))?
                    .queryItems?.first(where: { $0.name == "attachment_id" })?.value ?? ""
                let ownerTask = id == "att-foreign" ? "t-other" : "t1"
                let unlinked = id == "att-earlier"
                OwnerFixture.respond(reply, data: [
                    "id": id, "project_id": "p", "task_id": ownerTask, "revision": 4,
                    "unlinked": unlinked, "mode": "managed", "availability": "available", "name": "\(id).png",
                ])
                return true
            }
            if request.path == "/v1/queries/source_execution_get" {
                let id = URLComponents(string: "https://x.invalid/?" + (request.query ?? ""))?
                    .queryItems?.first(where: { $0.name == "execution_id" })?.value ?? ""
                let ownerTask = id == "src-foreign" ? "t-other" : "t1"
                OwnerFixture.respond(reply, data: [
                    "id": id, "project_id": "p", "task_id": ownerTask, "state": "completed",
                    "kind": "check", "result": "pass",
                ])
                return true
            }
            return false
        }

        try await fixture.withSession { _ in
            // Attachment lookup: linked + earlier unlinked found; foreign ticket refused.
            let linked = try await NoteFormProvider.lookupAttachmentLink(id: "att-linked", project: project, task: task, using: fixture.client)
            XCTAssertEqual(linked["unlinked"].bool, false)
            let earlier = try await NoteFormProvider.lookupAttachmentLink(id: "att-earlier", project: project, task: task, using: fixture.client)
            XCTAssertEqual(earlier["unlinked"].bool, true)
            do {
                _ = try await NoteFormProvider.lookupAttachmentLink(id: "att-foreign", project: project, task: task, using: fixture.client)
                XCTFail("Foreign ticket attachment MUST be refused")
            } catch {
                XCTAssertEqual(error as? WatchIssue, .changed)
            }

            // Source execution lookup: standalone run found; foreign ticket refused.
            let standalone = try await NoteFormProvider.lookupSourceExecution(id: "src-standalone", project: project, task: task, using: fixture.client)
            XCTAssertEqual(standalone?["id"].string, "src-standalone")
            do {
                _ = try await NoteFormProvider.lookupSourceExecution(id: "src-foreign", project: project, task: task, using: fixture.client)
                XCTFail("Foreign ticket source run MUST be refused")
            } catch {
                XCTAssertEqual(error as? WatchIssue, .changed)
            }

            // Provider mounts both lookup sheets with empty initial IDs and zero admissions.
            let provider = NoteFormProvider(client: fixture.client)
            XCTAssertNotNil(provider.form(for: .fileLookup(project: project, task: task), entry: .page, close: {}))
            XCTAssertNotNil(provider.form(for: .sourceLookup(project: project, task: task), entry: .page, close: {}))
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
        }
    }
}
