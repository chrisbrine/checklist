import AppKit
import ChecklistNotePanels
import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTrustedControls
import CryptoKit
import Foundation
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTestFixtures
@testable import ChecklistTestViews
@testable import ChecklistTransport

private final class RecordingHandOutPerformer: HandOutPerforming, @unchecked Sendable {
    let urls = Record<String>()
    let files = Record<String>()
    let revealed = Record<String>()
    let copied = Record<String>()

    @MainActor func openURL(_ url: URL) { urls.add(url.absoluteString) }
    @MainActor func openFile(_ url: URL, application: URL?) { files.add(url.path) }
    @MainActor func revealInFinder(_ url: URL) { revealed.add(url.path) }
    @MainActor func copyText(_ text: String) { copied.add(text) }
}

@MainActor
final class HandOutSecurityTests: XCTestCase {
    private let validHandle = TicketHandle("0123456789abcdef0123456789abcdef")

    /// Proof 5 (CL-917): A valid displayed file or link handle launches NOTHING, previews NOTHING,
    /// and writes NOTHING to the pasteboard without a fresh guarded native press (even for Copy).
    func testValidHandlesLaunchNothingAndWriteNothingOnOpenOrSyntheticPress() async throws {
        let recorder = RecordingHandOutPerformer()
        let payload = Data("verified bytes".utf8)
        let digest = SHA256.hash(data: payload).map { String(format: "%02x", $0) }.joined()
        let fixture = try makeFileFixture(payload: payload, digest: digest)
        let pbBefore = NSPasteboard.general.changeCount

        try await fixture.withSession { _ in
            let provider = NoteFormProvider(client: fixture.client, performer: recorder)
            let router = TicketIntentRouter(providers: [provider], strip: provider.strip)

            let fileIntent = TicketIntent.handOut(makeFileHandOutIntent(digest: digest))
            let link = try XCTUnwrap(VerifiedLink(try XCTUnwrap(URL(string: "https://example.com/guide"))))
            let linkIntent = TicketIntent.handOut(HandOutIntent(
                handle: validHandle,
                target: .link(project: TicketID("p"), record: TicketID("t1"), link: link)
            ))

            for intent in [fileIntent, linkIntent] {
                XCTAssertTrue(router.receive(intent))
                let form = try XCTUnwrap(router.activeForm)
                let hosted = HostedView(form.view, size: CGSize(width: 520, height: 340))
                try await Task.sleep(for: .milliseconds(150))
                // Synthetic presses on every DecisionButton (including Copy!) MUST be refused before settle/focus.
                let buttons = hosted.views(DecisionButton.self)
                XCTAssertFalse(buttons.isEmpty, "Hand-out actions must use guarded DecisionButton controls")
                for button in buttons {
                    button.performClick(nil)
                    _ = button.accessibilityPerformPress()
                }
                XCTAssertNil(hosted.previewFile, "Quick Look must not start on open")
                hosted.close()
                router.dismissForm()
            }

            XCTAssertEqual(recorder.urls.values, [], "Opening link panel must not open URL")
            XCTAssertEqual(recorder.files.values, [], "Opening file panel must not open external app")
            XCTAssertEqual(recorder.revealed.values, [], "Opening file panel must not reveal Finder")
            XCTAssertEqual(recorder.copied.values, [], "Even Copy must not fire without a fresh guarded press")
            XCTAssertEqual(NSPasteboard.general.changeCount, pbBefore, "Zero pasteboard writes permitted")
            XCTAssertTrue(fixture.requests("/v1/commands/attachment_read").isEmpty, "Opening panel must not lease bytes")
        }
    }

    /// Proof 6 (CL-917): After a real guarded action, Quick Look verifies exact SHA-256 and releases the file once.
    func testGuardedHandOutVerifiesDigestOpensAndReleasesTempFileOnce() async throws {
        let recorder = RecordingHandOutPerformer()
        let payload = Data("hello verified evidence".utf8)
        let digest = SHA256.hash(data: payload).map { String(format: "%02x", $0) }.joined()
        let fixture = try makeFileFixture(payload: payload, digest: digest)

        try await fixture.withSession { _ in
            fixture.device.permit(4)
            let model = HandOutPanelModel(intent: makeFileHandOutIntent(digest: digest), client: fixture.client, performer: recorder)
            await model.loadFileMetadata()
            XCTAssertEqual(model.displayName, "report.txt")
            XCTAssertNil(model.verifiedFile, "Metadata read downloads zero bytes")

            await model.performQuickLook()
            let stagedURL = try XCTUnwrap(model.verifiedFile?.url)
            XCTAssertTrue(model.showingQuickLook)
            XCTAssertTrue(FileManager.default.fileExists(atPath: stagedURL.path))

            await model.performRevealInFinder()
            await model.performOpenIn(application: nil)
            model.performCopy()
            XCTAssertEqual(recorder.revealed.values, [stagedURL.path])
            XCTAssertEqual(recorder.files.values, [stagedURL.path])
            XCTAssertEqual(recorder.copied.values, ["report.txt"])

            // Closing releases the temporary file cleanly and idempotently.
            model.releaseFile()
            XCTAssertFalse(model.showingQuickLook)
            XCTAssertNil(model.verifiedFile)
            XCTAssertFalse(FileManager.default.fileExists(atPath: stagedURL.path))
            model.releaseFile()
        }
    }

    func testLinkDisplayHighlightsHostStripsBidiAndShowsEncodedFormForNonASCII() throws {
        let ascii = try XCTUnwrap(VerifiedLink(try XCTUnwrap(URL(string: "https://example.com/docs/path?a=1"))))
        let asciiParts = HandOutLinkDisplay.format(ascii)
        XCTAssertEqual(asciiParts.scheme, "https://")
        XCTAssertEqual(asciiParts.host, "example.com")
        XCTAssertEqual(asciiParts.remainder, "/docs/path?a=1")
        XCTAssertNil(asciiParts.asciiEncoded)

        let unicode = try XCTUnwrap(VerifiedLink(try XCTUnwrap(URL(string: "https://example.com/caf%C3%A9/na%C3%AFve"))))
        let decodedCheck = HandOutLinkDisplay.format(unicode)
        XCTAssertEqual(decodedCheck.host, "example.com")
        // Non-ASCII literal path triggers explicit ASCII-encoded line.
        let literalNonASCII = try XCTUnwrap(VerifiedLink(try XCTUnwrap(URL(string: "https://example.com/caf\u{00E9}"))))
        let nonASCIIParts = HandOutLinkDisplay.format(literalNonASCII)
        XCTAssertEqual(nonASCIIParts.host, "example.com")
        XCTAssertNotNil(nonASCIIParts.asciiEncoded)
        XCTAssertTrue(nonASCIIParts.asciiEncoded?.contains("%C3%A9") == true)
    }

    func testCopyTextPanelWritesNothingToPasteboardOnOpen() async throws {
        let recorder = RecordingHandOutPerformer()
        let fixture = try OwnerFixture { request, reply, _ in
            if request.path == "/v1/projects/p/tickets/t1" {
                OwnerFixture.respond(reply, data: ["task": ["id": "t1", "project_id": "p", "brief": "Exact markdown source"]])
                return true
            }
            return false
        }
        try await fixture.withSession { _ in
            let copyIntent = CopyTextIntent(project: TicketID("p"), target: .ticket(TicketID("t1")), part: .source)
            let fetched = try await CopyTextPanelView.fetchText(for: copyIntent, using: fixture.client)
            XCTAssertEqual(fetched, "Exact markdown source")

            let view = CopyTextPanelView(intent: copyIntent, client: fixture.client, entry: .page, performer: recorder) {}
            let hosted = HostedView(view, size: CGSize(width: 480, height: 260))
            try await Task.sleep(for: .milliseconds(120))
            for button in hosted.views(DecisionButton.self) { button.performClick(nil) }
            hosted.close()
            XCTAssertEqual(recorder.copied.values, [], "Copy text panel must not copy without guarded native press")
        }
    }

    /// Border invariant: `ChecklistNotePanels` MUST NEVER import WebKit, ChecklistSharedWeb, or ChecklistSharedTickets.
    func testChecklistNotePanelsHasZeroWebKitOrSharedWebImports() throws {
        try assertNativePanelImports("ChecklistNotePanels")
    }

    private func makeFileHandOutIntent(digest: String) -> HandOutIntent {
        HandOutIntent(
            handle: validHandle,
            target: .file(DisplayedFileTarget(
                project: TicketID("p"), task: TicketID("t1"), attachment: TicketID("att-1"),
                version: TicketID("1"), digest: TicketID(digest)
            ))
        )
    }

    /// CL-1023: the panel reads the file once more, and says so when that fails too.
    func testAHandOutFileIsReadOnceMore() async throws {
        try await readHandOut([.cut], issue: nil)
        try await readHandOut([.refused(410, "READ_HOLD_EXPIRED")], issue: nil)
        try await readHandOut([.cut, .cut], issue: "The file did not arrive. Checklist tried twice.")
    }

    private func readHandOut(_ faults: [FileFault], issue: String?) async throws {
        let payload = Data("hello verified evidence".utf8), digest = payload.ownerDigest, trouble = FileTrouble(faults, size: payload.count)
        let fixture = try makeFileFixture(payload: payload, digest: digest, first: trouble.answer)
        try await fixture.withSession { _ in
            fixture.device.permit(9)
            let model = HandOutPanelModel(intent: makeFileHandOutIntent(digest: digest), client: fixture.client, performer: RecordingHandOutPerformer())
            await model.performQuickLook()
            XCTAssertEqual(model.verifiedFile == nil, issue != nil, "\(faults)")
            XCTAssertEqual(model.issue, issue)
            XCTAssertEqual(trouble.permits.values.count, 2)
            await model.performQuickLook()
            XCTAssertNotNil(model.verifiedFile, "Another press reads it again")
            XCTAssertNil(model.issue)
            model.releaseFile()
        }
    }

    private func makeFileFixture(payload: Data, digest: String, first: @escaping OwnerFixture.Route = { _, _, _ in false }) throws -> OwnerFixture {
        let holdID = UUID().uuidString.lowercased()
        let grantID = UUID().uuidString.lowercased()
        let expiry = ISO8601DateFormatter().string(from: Date().addingTimeInterval(300))
        return try OwnerFixture { request, reply, service in
            if first(request, reply, service) { return true }
            if request.path == "/v1/queries/attachment_read" {
                OwnerFixture.respond(reply, data: [
                    "id": "att-1", "project_id": "p", "task_id": "t1", "revision": 2, "object_version": 1,
                    "sha256": digest, "size": payload.count, "mode": "managed", "unlinked": false,
                    "availability": "available", "name": "report.txt", "mime_type": "text/plain",
                ])
                return true
            }
            if request.path == "/v1/commands/attachment_read" {
                let transferURL = service.origin.description + "/checklist-managed/projects/p/attachments/att-1?grant=read"
                OwnerFixture.accept(request, using: service, reply, data: [
                    "id": "att-1", "project_id": "p", "task_id": "t1", "revision": 2, "object_version": 1,
                    "sha256": digest, "size": payload.count, "length": payload.count, "offset": 0, "eof": true,
                    "unlinked": false, "representation": "original", "content_type": "text/plain",
                    "read_hold_id": holdID,
                    "transfer": ["url": transferURL, "expires_at": expiry, "headers": ["x-checklist-grant": grantID]],
                ])
                return true
            }
            if request.path == "/v1/commands/attachment_read_release" {
                OwnerFixture.accept(request, using: service, reply, data: ["read_hold_id": holdID])
                return true
            }
            if request.path == "/checklist-managed/projects/p/attachments/att-1" {
                reply.send(200, bytes: payload, headers: [
                    "Content-Type": "application/octet-stream",
                    "Cache-Control": "no-store",
                ])
                return true
            }
            return false
        }
    }
}
