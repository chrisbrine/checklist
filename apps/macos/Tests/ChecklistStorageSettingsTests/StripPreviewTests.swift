import ChecklistTestFixtures
@testable import ChecklistMediaTestFixtures
import ChecklistTestViews
import XCTest
@testable import ChecklistMedia
@testable import ChecklistOwner
@testable import ChecklistSharedWeb
@testable import ChecklistStyle
@testable import ChecklistTransport

/// CL-1023: once a small preview stayed empty and nobody could say why. The log of the app now gets the kind of the error, and nothing else.
extension SharedDeskTests {
    func testTheKindOfAPreviewErrorHoldsNoData() {
        let secret = "Grub take 1 /Users/owner/take.mp4"
        let deep = NSError(domain: "NSOSStatusErrorDomain", code: -12848, userInfo: [NSLocalizedDescriptionKey: secret])
        let system = NSError(domain: "AVFoundationErrorDomain", code: -11829, userInfo: [
            NSLocalizedDescriptionKey: secret, NSURLErrorKey: URL(filePath: "/Users/owner/take.mp4"), NSUnderlyingErrorKey: deep,
        ])
        let kinds: [(any Error, String)] = [
            (WatchIssue.changed, "WatchIssue.changed"), (MediaPlaybackBudget.Refusal.decoding, "Refusal.decoding"),
            (MediaPlaybackBudget.Refusal.limit(secret), "Refusal.limit"), (ClientError.outcomeUnknown(secret), "ClientError.outcomeUnknown"),
            (ClientError.refused(status: 410, code: "READ_HOLD_EXPIRED"), "refused 410 READ_HOLD_EXPIRED"),
            (ClientError.refused(status: 404, code: secret), "refused 404 (other)"), (ClientError.refused(status: 503, code: nil), "refused 503 none"),
            (CancellationError(), "Swift.CancellationError 1"), (URLError(.timedOut), "NSURLErrorDomain -1001"),
            (system, "AVFoundationErrorDomain -11829, NSOSStatusErrorDomain -12848"), (NSError(domain: secret, code: 7), "(other) 7"),
        ]
        for (error, kind) in kinds { XCTAssertEqual(PreviewLog.kind(of: error), kind) }
    }

    /// The file of the take cannot be played. The strip says so, and the log has one line for it, also after Retry.
    func testAnEmptyPreviewLeavesItsKindInTheLogOnce() async throws {
        let network = try await MediaPageNetwork([.init()])
        network.faults.add((item: 0, bytes: Data("not a movie".utf8), isNamed: true))
        try await network.open(windows: 0) { _, fixture in
            let session = StripSession(), view = HostedView(DecisionStrip(session: session))
            defer { view.close(); session.clear() }
            let before = PreviewLog.noted
            session.display(try selection(0), client: fixture.client)
            try await view.wait("the failure") { view.shows("Preview unavailable. Inspect in Closer look.") && view.isEnabled("Retry") }
            let new = PreviewLog.noted.subtracting(before)
            XCTAssertEqual(new.count, 1, "\(new)")
            XCTAssertTrue(new.allSatisfy { $0.hasPrefix("playing: ") }, "\(new)")
            try await view.press("Retry")
            try await view.wait("the second failure") { view.shows("Preview unavailable. Inspect in Closer look.") && view.isEnabled("Retry") }
            XCTAssertEqual(PreviewLog.noted.subtracting(before), new)
        }
    }

    // MARK: The second try

    /// One file for each case, read as the strip and as the page read it. `tries` counts the permits that were asked for.
    private func read(_ faults: [FileFault], tries: Int, works: Bool, line: UInt = #line) async throws {
        for isStrip in [true, false] {
            let network = try await MediaPageNetwork([.init()]), bytes = network.bytes(0, "take.mp4")
            let trouble = FileTrouble(faults, size: bytes.count)
            try await network.open(windows: 0, first: trouble.answer) { _, fixture in
                fixture.device.permit(9)
                let session = StripSession()
                defer { session.clear() }
                let card = try await open(session, fixture.client, 0), file = try XCTUnwrap(card.review?.stripPictures.first)
                let what = "\(isStrip ? "strip" : "page"), \(faults.first.map { "\($0)" } ?? "no fault") × \(faults.count)"
                do {
                    let data = isStrip ? try await strip(file, fixture.client) : try await page(file, fixture.client)
                    XCTAssertEqual(data, bytes, what, line: line)
                    XCTAssertTrue(works, what, line: line)
                } catch { XCTAssertFalse(works, "\(what): \(error)", line: line) }
                XCTAssertEqual(trouble.permits.values.count, tries, what, line: line)
            }
        }
    }

    private func strip(_ file: MediaOriginal, _ client: ChecklistClient) async throws -> Data {
        let picture = VerifiedThumbnail(file: file, client: client, rate: 8, play: false, onScreen: { true }, isSettled: { true }, finished: { _ in })
        let lease = try await picture.readFile()
        defer { lease.discard() }
        return try Data(contentsOf: lease.url)
    }

    private func page(_ file: MediaOriginal, _ client: ChecklistClient) async throws -> Data {
        guard case .managed(let reference, _, _, let version, let digest, let size) = file else { throw WatchIssue.unsupported }
        let address = "checklist-app://localhost/v1/web/projects/p1_70/media/round/item-0/target-0/\(reference.rawValue)?object_version=\(version)&sha256=\(digest)"
        let key = try AssetKey(XCTUnwrap(URL(string: address)), project: .init(id: "p", name: "Fixture project"))
        return try await NativeAssets(client: client, project: "p", view: UUID().uuidString).load(key, size: size).bytes
    }

    func testAFileIsReadOnceMoreWhenItsPermitEndedOrTheTransferWasCut() async throws {
        for fault in [FileFault.refused(410, "READ_HOLD_EXPIRED"), .refused(410, "ATTACHMENT_READ_EXPIRED"), .cut, .late] {
            try await read([fault], tries: 2, works: true)
        }
    }

    func testTheSecondFailureOfAFileIsTheLast() async throws {
        for fault in [FileFault.refused(410, "READ_HOLD_EXPIRED"), .cut] { try await read(Array(repeating: fault, count: 9), tries: 2, works: false) }
        try await read([.cut, .refused(403, "SCOPE_DENIED")], tries: 2, works: false)
    }

    func testARefusalIsNeverTriedAgain() async throws {
        for fault in [FileFault.refused(403, "SCOPE_DENIED"), .refused(401, "UNAUTHORIZED"), .refused(404, "NOT_FOUND"), .refused(410, "OBJECT_UNAVAILABLE")] {
            try await read([fault], tries: 1, works: false)
        }
    }

    /// What the owner sees: the small preview is there at once, without Retry and without a line in the log.
    func testAPermitThatEndedLeavesNoEmptyPreview() async throws {
        let network = try await MediaPageNetwork([.init()])
        let trouble = FileTrouble([.refused(410, "READ_HOLD_EXPIRED")], size: 0)
        try await network.open(windows: 0, first: trouble.answer) { _, fixture in
            let session = StripSession(), view = HostedView(DecisionStrip(session: session)), before = PreviewLog.noted
            defer { view.close(); session.clear() }
            session.display(try selection(0), client: fixture.client)
            try await view.wait("the small preview") { view.views(WitnessView.self).first?.drawn != nil || session.card?.failed == true }
            XCTAssertEqual(session.card?.failed, false)
            XCTAssertFalse(view.shows("Preview unavailable. Inspect in Closer look."))
            XCTAssertEqual(trouble.permits.values.count, 2)
            XCTAssertEqual(PreviewLog.noted, before)
        }
    }

    /// Closer look from the page names its file in its own way. It follows the same rule, in the sheet that the owner sees.
    func testCloserLookFromThePageReadsItsFileOnceMore() async throws {
        for faults in [[FileFault.refused(410, "READ_HOLD_EXPIRED")], [.cut], [.cut, .cut]] { try await closerLook(faults) }
    }

    private func closerLook(_ faults: [FileFault]) async throws {
        let network = try await MediaPageNetwork([.init()]), bytes = network.bytes(0, "take.mp4"), trouble = FileTrouble(faults, size: bytes.count)
        try await network.open(windows: 0, first: trouble.answer) { _, fixture in
            let view = HostedView(DesktopInspection(targets: try pageTargets(bytes), client: fixture.client, done: {}), size: CGSize(width: 700, height: 600))
            defer { view.close() }
            try await view.press("Inspect original")
            if faults.count == 2 {
                try await view.wait("the reason") { view.shows("The file did not arrive. Checklist tried twice.") }
                XCTAssertEqual(trouble.permits.values.count, 2)
                try await view.press("Try again")
            }
            try await view.wait("the file") { view.previewFile != nil || view.isEnabled("Try again") }
            XCTAssertNotNil(view.previewFile, "\(faults): \(view.texts)")
            XCTAssertEqual(trouble.permits.values.count, faults.count + 1)
        }
    }

    /// The file of the first take, as the page's list shows it.
    private func pageTargets(_ bytes: Data) throws -> [DesktopOriginal] {
        let row = try wire(["id": "item-0", "project_id": "p", "round_id": "round", "target_id": "target-0", "revision": "3", "originals": [
            ["reference_id": "00000000-0000-4000-8000-000000000000", "filename": "take.mp4", "version": "1", "size": String(bytes.count), "sha256": bytes.ownerDigest],
        ]])
        let sheet = try DisplayedMedia().inspect(["round": "round", "item": "item-0", "target": "target-0", "reference": ""], project: "p", waiting: [row])
        guard case .inspect(let targets) = sheet else { throw WatchIssue.denied }
        return targets
    }
}
