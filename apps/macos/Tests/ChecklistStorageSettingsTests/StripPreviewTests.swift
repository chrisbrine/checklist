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
}

/// What goes wrong with one try to read a file. `late`: the transfer server gets a permit that has just ended.
private enum FileFault { case refused(Int, String), cut, late }

/// The first tries go wrong as the list says, and every later one is answered by the network itself.
private final class FileTrouble: Sendable {
    let permits = Record<String>()
    private let faults: [FileFault], size: Int

    init(_ faults: [FileFault], size: Int) { (self.faults, self.size) = (faults, size) }

    func answer(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        let noStore = ["Cache-Control": "no-store"], isPermit = request.path == "/v1/commands/media_original_read"
        if isPermit { permits.add(request.path) }
        let at = permits.values.count - 1
        guard isPermit || request.path.hasPrefix("/checklist-managed/"), faults.indices.contains(at) else { return false }
        switch faults[at] {
        case .refused(let status, let code) where isPermit: reply.json(status, ["error": ["code": code]], headers: noStore)
        case .late where !isPermit: reply.send(403, headers: noStore)
        case .cut where !isPermit:
            reply.start(200, headers: noStore.merging(["Content-Length": String(size), "Connection": "close"]) { old, _ in old })
            reply.write(Data(count: size / 2))
            reply.end()
        default: return false
        }
        return true
    }
}
