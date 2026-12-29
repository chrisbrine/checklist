import ChecklistTestViews
import SwiftUI
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTestFixtures
@testable import ChecklistTransport

/// CL-1023: Closer look and the attachments of a ticket read a file once more, as the strip and the page do. The owner reads what happens.
@MainActor
final class SecondReadTests: XCTestCase {
    /// A take and an attachment in Closer look, and an attachment on its ticket.
    private enum Place: CaseIterable { case take, proof, ticket }

    private struct Opening {
        let view: HostedView, place: Place, trouble: FileTrouble, held: Record<@Sendable () -> Void>
        private var button: String { place == .ticket ? "Original" : "Inspect original" }
        @MainActor var isOpen: Bool { place == .ticket ? view.texts.contains { $0.hasSuffix("version 3") } : view.previewFile != nil }
        @MainActor var isWaiting: Bool { view.shows("Verifying original…") || view.shows("Verifying file…") || isRepeating }
        @MainActor var isRepeating: Bool { view.texts.contains { $0.hasPrefix("The file did not arrive the first time.") && $0.contains("from the start") } }
        @MainActor var saysMissed: Bool { view.shows("The file did not arrive. Checklist tried twice.") }
        @MainActor var offersMore: Bool { saysMissed || view.isEnabled("Try again") }
        @MainActor var words: String { "\(place): \(view.texts)" }
        var permits: Int { trouble.permits.values.count }
        @MainActor func press() async throws { try await view.press(button) }
        @MainActor func waitForFile() async throws { try await view.wait("the file in \(place)") { isOpen || offersMore } }
    }

    /// Opens a file over a network whose first tries go wrong. `answer` may take a request in the place of the server.
    private func open(_ place: Place, _ faults: [FileFault], isHeld: Bool = false,
                      answer: @escaping @Sendable (MediaFixture, Int, LoopbackHTTPS.Request, LoopbackHTTPS.Reply) -> Bool = { _, _, _, _ in false },
                      _ test: (Opening) async throws -> Void) async throws {
        let model = MediaFixture(place == .take ? [.mixedOriginals] : []), held = Record<@Sendable () -> Void>()
        let trouble = FileTrouble(faults, size: place == .take ? MediaFixture.original.count : MediaFixture.attached.count)
        let fixture = try OwnerFixture { request, reply, service in
            if trouble.answer(request, reply, service) || answer(model, trouble.permits.values.count, request, reply) { return true }
            guard isHeld, request.path.hasPrefix("/checklist-managed/"), trouble.permits.values.count == 2 else { return model.route(request, reply, service) }
            held.add { _ = model.route(request, reply, service) }
            return true
        }
        try await fixture.withSession { _ in
            fixture.device.permit(20)
            let view = try await surface(place, fixture.client), opening = Opening(view: view, place: place, trouble: trouble, held: held)
            defer { view.close() }
            try await opening.press()
            try await test(opening)
        }
    }

    private func surface(_ place: Place, _ client: ChecklistClient) async throws -> HostedView {
        guard place != .ticket else {
            let row = try wire(["id": "proof", "project_id": "p", "task_id": "t", "name": "proof.txt", "mode": "managed", "availability": "available",
                                "revision": 5, "object_version": 3, "sha256": MediaFixture.attached.ownerDigest])
            let target = try XCTUnwrap(EvidenceTarget(row, ticket: WatchID("p", "t")))
            return HostedView(EvidenceView(target: target, client: client, connected: true))
        }
        let review = try await MediaReview.read(client, entry: InboxEntry(wire(mediaEntry())))
        return HostedView(CloserLook(targets: review.evidence.filter { place == .proof || $0.name == "managed.txt" }, client: client))
    }

    /// The same steps in every place, once for each list of faults.
    private func everywhere(_ lists: [FileFault]..., isHeld: Bool = false, _ test: (Opening) async throws -> Void) async throws {
        for place in Place.allCases { for faults in lists { try await open(place, faults, isHeld: isHeld, test) } }
    }

    func testAFileIsReadOnceMoreEverywhere() async throws {
        try await everywhere([.refused(410, "READ_HOLD_EXPIRED")], [.cut], [.late]) { opening in
            try await opening.waitForFile()
            XCTAssertTrue(opening.isOpen, opening.words)
            XCTAssertEqual(opening.permits, 2, opening.words)
        }
    }

    func testTheSecondFailureSaysSoAndTheOwnerCanGoOn() async throws {
        try await everywhere([.cut, .cut]) { opening in
            try await opening.view.wait("the reason in \(opening.place)") { opening.saysMissed && opening.view.isEnabled("Try again") }
            try await Task.sleep(for: .milliseconds(300))
            XCTAssertEqual(opening.permits, 2, "Nothing begins by itself, " + opening.words)
            XCTAssertFalse(opening.isWaiting)
            try await opening.view.press("Try again")
            try await opening.view.wait("the file in \(opening.place)") { opening.isOpen }
            XCTAssertFalse(opening.saysMissed)
            XCTAssertEqual(opening.permits, 3)
        }
    }

    func testARefusalIsFinal() async throws {
        try await everywhere([.refused(403, "SCOPE_DENIED")], [.refused(404, "NOT_FOUND")]) { opening in
            try await opening.view.wait("the end in \(opening.place)") { opening.permits > 0 && !opening.isWaiting }
            try await Task.sleep(for: .milliseconds(200))
            XCTAssertEqual(opening.permits, 1, opening.words)
            XCTAssertFalse(opening.isOpen || opening.offersMore, opening.words)
        }
    }

    /// Between the two tries somebody saves other content. The owner asked for the file of before.
    func testTheSecondTryNeverOpensAnotherVersion() async throws {
        for place in Place.allCases {
            let words = place == .ticket ? "The selected evidence changed" : "The target changed. Refresh and inspect the current version."
            try await open(place, [.cut], answer: { Self.saveOther(place, $0, $1, $2, $3) }, { opening in
                try await opening.view.wait("the reason in \(place)") { opening.view.shows(words) }
                XCTAssertFalse(opening.isOpen || opening.offersMore, opening.words)
            })
        }
    }

    private nonisolated static func saveOther(_ place: Place, _ model: MediaFixture, _ permits: Int, _ request: LoopbackHTTPS.Request,
                                              _ reply: LoopbackHTTPS.Reply) -> Bool {
        if permits == 2 { model.changes.add(place == .take ? "wrong-lease-version" : "same-bytes-replacement") }
        guard place == .ticket, permits >= 1, request.path == "/v1/queries/attachment_read" else { return false }
        OwnerFixture.respond(reply, data: ["id": "proof", "project_id": "p", "task_id": "t", "name": "proof.txt", "mode": "managed",
                                           "availability": "available", "revision": 6, "object_version": 4,
                                           "size": MediaFixture.attached.count, "sha256": MediaFixture.attached.ownerDigest])
        return true
    }

    /// A transfer cannot go on where it broke off. The owner reads that it begins again, and can stop it.
    func testALongFileBeginsAgainWithAWordAndCanBeStopped() async throws {
        try await everywhere([.cut], isHeld: true) { opening in
            let place = opening.place
            try await opening.view.wait("the word in \(place)") { opening.isRepeating && opening.view.isEnabled("Stop") && opening.held.values.count == 1 }
            try await opening.view.press("Stop")
            try await opening.view.wait("the end in \(place)") { !opening.isWaiting }
            opening.held.values.first?()
            try await Task.sleep(for: .milliseconds(300))
            XCTAssertFalse(opening.isOpen || opening.offersMore, opening.words)
            try await opening.press()
            try await opening.view.wait("the file in \(place)") { opening.isOpen }
        }
    }

    /// CL-1023 (W3): opening another already-cached file clears the error banner of a file that failed twice.
    func testOpeningCachedSecondFileClearsPriorFailureBanner() async throws {
        let model = MediaFixture([.mixedOriginals])
        let managedTrouble = FileTrouble([.cut, .cut], size: MediaFixture.original.count)
        let fixture = try OwnerFixture { request, reply, service in
            let isManaged = request.path == "/v1/commands/media_original_read"
                || request.path.contains("/media-originals/")
                || (request.path.hasPrefix("/checklist-managed/") && !request.path.contains("/attachments/"))
            if isManaged, managedTrouble.answer(request, reply, service) { return true }
            return model.route(request, reply, service)
        }
        try await fixture.withSession { _ in
            fixture.device.permit(12)
            let review = try await MediaReview.read(fixture.client, entry: InboxEntry(wire(mediaEntry())))
            let targets = review.evidence
            XCTAssertEqual(targets.count, 2, "Expected two files (attachment + managed original)")
            let (window, view) = try hostedCloserLook(targets: targets, client: fixture.client)
            defer { view.close() }

            // 1. Open file 0 (proof.txt) so it is cached in `files[target]`.
            try await pressInspect(in: window, view: view, index: 0)
            try await view.wait("cached file preview") { view.previewFile != nil }
            let cachedURL = try XCTUnwrap(view.previewFile)

            // 2. Open file 1 (managed.txt); it fails twice and shows the error banner + Try again.
            try await pressInspect(in: window, view: view, index: 1)
            try await view.wait("second-try failure for file 1") {
                view.shows("The file did not arrive. Checklist tried twice.") && view.isEnabled("Try again")
            }

            // 3. Open file 0 (proof.txt) again from cache: the banner for file 1 must clear.
            try await pressInspect(in: window, view: view, index: 0)
            try await view.wait("reopened cached file preview") { view.previewFile == cachedURL }
            XCTAssertFalse(view.shows("The file did not arrive. Checklist tried twice."), "Stale error banner from file 1 stayed over cached file 0")
            XCTAssertFalse(view.isEnabled("Try again"), "Retry for file 1 must not remain above cached file 0")
        }
    }

    private func hostedCloserLook(targets: [MediaOriginal], client: ChecklistClient) throws -> (NSWindow, HostedView) {
        _ = NSApplication.shared
        let host = NSHostingView(rootView: CloserLook(targets: targets, client: client).frame(width: 900, height: 700, alignment: .topLeading))
        host.frame = CGRect(x: 0, y: 0, width: 900, height: 700)
        let window = NSWindow(contentRect: host.frame, styleMask: [.borderless], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = host
        host.layoutSubtreeIfNeeded()
        return (window, try HostedView(of: window))
    }

    private func pressInspect(in window: NSWindow, view: HostedView, index: Int) async throws {
        try await view.wait("Inspect original button \(index)") { inspectButtons(in: window).count > index }
        let button = inspectButtons(in: window)[index]
        _ = button.perform(NSSelectorFromString("accessibilityPerformPress"))
    }

    private func inspectButtons(in window: NSWindow) -> [NSObject] {
        guard let root = window.contentView else { return [] }
        var found: [NSObject] = [], stack: [NSObject] = [root]
        while let element = stack.popLast() {
            let role = element.value(forKey: "accessibilityRole") as? String
            let label = (element.value(forKey: "accessibilityLabel") as? String) ?? (element.value(forKey: "accessibilityTitle") as? String)
            if role == NSAccessibility.Role.button.rawValue, label == "Inspect original" { found.append(element) }
            if let children = element.value(forKey: "accessibilityChildren") as? [NSObject] { stack += children.reversed() }
        }
        return found
    }
}

private struct CloserLook: View {
    let targets: [MediaOriginal]
    let client: ChecklistClient
    @State private var inspected = Set<MediaOriginal>()

    var body: some View { OwnerInspectionView(targets: targets, client: client, inspected: $inspected, openingInspects: true) }
}
