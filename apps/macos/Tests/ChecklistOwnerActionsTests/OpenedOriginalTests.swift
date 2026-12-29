@testable import ChecklistNeedsYou
@testable import ChecklistTestFixtures
import ChecklistTestViews
import SwiftUI
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTransport

/// CL-814: opening a verified original is the only way to mark a media original as inspected.
@MainActor
final class OpenedOriginalTests: XCTestCase {
    func testOpeningAVerifiedFileMarksItInspected() async throws {
        try await withReview([]) { review, fixture in
            let marks = InspectionMarks()
            let view = HostedView(InspectionSurface(targets: review.evidence, client: fixture.client, marks: marks))
            defer { view.close() }
            fixture.device.permit(2)
            XCTAssertTrue(marks.inspected.isEmpty)
            try await view.press("Inspect original")
            try await view.wait("the first opening to mark the original") { marks.inspected == Set(review.evidence) }
            marks.inspected = []
            try await view.press("Inspect original")
            try await view.wait("the open file to mark the original again") { marks.inspected == Set(review.evidence) }
            XCTAssertEqual(fixture.requests("/v1/commands/attachment_read").count, 1)
            XCTAssertFalse(view.shows("Mark inspected"))
        }
    }

    func testClosingTheWindowWithAnOpenOriginalRemovesItsFile() async throws {
        try await withReview([]) { review, fixture in
            let view = HostedView(InspectionSurface(targets: review.evidence, client: fixture.client, marks: InspectionMarks()))
            fixture.device.permit(2)
            try await view.press("Inspect original")
            try await view.wait("the open original") { view.previewFile != nil }
            let file = try XCTUnwrap(view.previewFile)
            XCTAssertTrue(FileManager.default.fileExists(atPath: file.path))
            view.close()
            try await view.wait("the end of the preview") { view.previewFile == nil }
            try await view.wait("the removal of the file") { !FileManager.default.fileExists(atPath: file.path) }
        }
    }

    /// CL-817: another change does not end the read. A media change does, and then the owner can open the original again.
    func testAChangeDoesNotBlockAnOpeningOriginal() async throws {
        try await withHeldRead("/v1/commands/media_original_read", [.mixedOriginals]) { fixture, held in
            let review = try await MediaReview.read(fixture.client, entry: InboxEntry(wire(mediaEntry())))
            let marks = InspectionMarks()
            let view = HostedView(InspectionSurface(targets: review.evidence.filter { $0.name == "managed.txt" },
                                                    client: fixture.client, marks: marks))
            defer { view.close() }
            try await view.press("Inspect original")
            try await view.wait("the held read") { held.values.count == 1 }
            await fixture.client.invalidateProjections(for: [Self.change("media_round")])
            try await view.wait("the end of the read") { view.shows("Information may be out of date") && !view.shows("Verifying original…") }
            try await view.press("Inspect original")
            try await view.wait("another read") { held.values.count == 2 }
            await fixture.client.invalidateProjections(for: [Self.change("task")])
            held.values.last?()
            try await view.wait("the opened original") { marks.inspected.count == 1 }
        }
    }

    /// CL-817: a change of media or of a request ends a held media read, whereas a task change does not.
    func testAChangeDoesNotLeaveTheReviewUnopened() async throws {
        try await withHeldRead("/v1/queries/media_item_get", []) { fixture, held in
            let entry = try InboxEntry(wire(mediaEntry()))
            let read = Task { try await readReviewRetryingInvalidations(fixture.client, entry: entry) }
            defer { read.cancel() }
            for (count, family) in ["media_round", "request", "task"].enumerated() {
                try await waitForHeldCount(min(count + 1, 3), in: held)
                await fixture.client.invalidateProjections(for: [Self.change(family)])
            }
            held.values.last?()
            let review = try await read.value
            XCTAssertFalse(review.evidence.isEmpty)
            XCTAssertEqual(held.values.count, 3, "A task change must not end the read")
        }
    }

    private func readReviewRetryingInvalidations(_ client: ChecklistClient, entry: InboxEntry) async throws -> MediaReview {
        for namespace in sequence(first: UUID().uuidString, next: { _ in UUID().uuidString }) {
            do {
                return try await readReview(client, entry: entry, namespace: namespace)
            } catch is CancellationError where !Task.isCancelled { continue }
        }
        throw CancellationError()
    }

    private func readReview(_ client: ChecklistClient, entry: InboxEntry, namespace: String) async throws -> MediaReview {
        try await OwnerReadNamespace.$current.withValue(namespace) {
            try await MediaReview.read(client, entry: entry)
        }
    }

    private func waitForHeldCount(_ target: Int, in held: Record<@Sendable () -> Void>) async throws {
        for _ in 0..<250 where held.values.count != target {
            try await Task.sleep(for: .milliseconds(20))
        }
        XCTAssertEqual(held.values.count, target)
    }

    private static func change(_ family: String) -> ResourceInvalidation {
        .init(id: UUID().uuidString, projectID: "p", entityID: "x", entityKind: family, kind: "updated", revision: 1, occurredAt: nil,
              delivery: nil)
    }

    private func withHeldRead(_ path: String, _ flags: Set<MediaFixture.Flag>,
                              _ test: (OwnerFixture, Record<@Sendable () -> Void>) async throws -> Void) async throws {
        let model = MediaFixture(flags), held = Record<@Sendable () -> Void>()
        let fixture = try OwnerFixture { request, reply, service in
            guard request.path == path else { return model.route(request, reply, service) }
            held.add { _ = model.route(request, reply, service) }
            return true
        }
        try await fixture.withSession { _ in
            fixture.device.permit(4)
            try await test(fixture, held)
        }
    }

    func testOpeningVerifiedTextMarksItInspected() async throws {
        try await withReview([.inlineText]) { review, fixture in
            let marks = InspectionMarks()
            let view = HostedView(InspectionSurface(targets: review.evidence, client: fixture.client, marks: marks))
            defer { view.close() }
            try await view.press("Inspect text")
            try await view.wait("the shown text to mark the original") { marks.inspected == Set(review.evidence) }
        }
    }

    func testAFileThatFailsVerificationStaysUninspected() async throws {
        let model = MediaFixture([])
        let fixture = try OwnerFixture { request, reply, service in
            guard request.path == "/checklist-managed/projects/p/attachment" else { return model.route(request, reply, service) }
            reply.send(200, bytes: Data("other bytes, same lease".utf8), headers: ["Cache-Control": "no-store"])
            return true
        }
        try await fixture.withSession { _ in
            let review = try await MediaReview.read(fixture.client, entry: InboxEntry(wire(mediaEntry())))
            let marks = InspectionMarks()
            let view = HostedView(InspectionSurface(targets: review.evidence, client: fixture.client, marks: marks))
            defer { view.close() }
            fixture.device.permit(2)
            try await view.press("Inspect original")
            try await view.wait("the refused bytes") { !fixture.requests("/checklist-managed/projects/p/attachment").isEmpty }
            try await view.wait("the end of the read") { !view.shows("Verifying original…") }
            XCTAssertTrue(marks.inspected.isEmpty)
        }
    }

    func testTicketEvidenceKeepsItsOwnInspectedButton() async throws {
        try await withReview([]) { review, fixture in
            try await withInspection(review, client: fixture.client, openingInspects: false) { view, marks in
                fixture.device.permit(2)
                try await view.press("Inspect original")
                try await view.wait("the explicit button") { view.isEnabled("Mark inspected") }
                XCTAssertTrue(marks.inspected.isEmpty)
                try await view.press("Mark inspected")
                try await view.wait("the explicit mark") { marks.inspected == Set(review.evidence) }
            }
        }
    }

    private func withReview(_ flags: Set<MediaFixture.Flag>,
                            _ test: (MediaReview, OwnerFixture) async throws -> Void) async throws {
        let fixture = try OwnerFixture(route: MediaFixture(flags).route)
        try await fixture.withSession { _ in
            try await test(try await MediaReview.read(fixture.client, entry: InboxEntry(wire(mediaEntry()))), fixture)
        }
    }
}

/// CL-814 & CL-824: inspection requirements stay enforced across relaunch, and acknowledging a decision receipt retires its companion publication.
@MainActor
final class RetryAfterRelaunchTests: XCTestCase {
    private let hint = "Open each original above first: proof.txt."

    func testRetryOriginalPublicationAndDecisionNameTheMissingInspection() async throws {
        try await withPublishedReview { review, fixture in
            let approval = MediaDecisionConfirmation(disposition: "accepted", note: "", winner: nil)
            XCTAssertEqual(MediaDecisionStep.inspection(review, inspected: []), hint)
            XCTAssertEqual(MediaDecisionStep.decision(review, inspected: [], choice: approval), hint)
            try await withInspection(review, client: fixture.client) { view, marks in
                fixture.device.permit(2)
                try await view.press("Inspect original")
                try await view.wait("inspected") { marks.inspected == Set(review.evidence) }
                XCTAssertNil(MediaDecisionStep.inspection(review, inspected: marks.inspected))
                XCTAssertNil(MediaDecisionStep.decision(review, inspected: marks.inspected, choice: approval))
            }
        }
    }

    private func withPublishedReview(
        _ body: (MediaReview, OwnerFixture) async throws -> Void
    ) async throws {
        let model = MediaFixture([])
        model.publicationIDs.add("already-published")
        let fixture = try OwnerFixture(route: model.route)
        try await fixture.withSession { _ in
            let raw = try wire(mediaEntry(state: "open", target: "published-target"))
            try await body(try await MediaReview.read(fixture.client, entry: InboxEntry(raw)), fixture)
        }
    }

    /// CL-824: this Mac published the round and decided the take. Until the owner acknowledges it, the receipt stands alone, and both leave together.
    func testTheReceiptOfADecisionComesBeforeTheKeptPublication() async throws {
        let fixture = try OwnerFixture(route: MediaFixture([.dropDecision]).route)
        try await fixture.withSession { scope in
            let draft = try InboxEntry(wire(mediaEntry()))
            try await self.publishAndDecide(draft, scope: scope, fixture: fixture)
            let kept = try await MediaDecisionHistory.entries(using: fixture.client), told = Record<Bool>()
            let view = HostedView(ScrollView { MediaReceiptDetail(entry: kept[0], client: fixture.client, didSend: { told.add(true) }) })
            defer { view.close() }
            try await view.wait("the receipt alone") { view.isEnabled("Acknowledge receipt") && !view.texts.contains { $0.hasPrefix("Sign decision") } }
            XCTAssertTrue(told.values.isEmpty, "The list knows this receipt")
            try await view.press("Acknowledge receipt")
            try await view.wait("the told list") { told.values.count == 1 }
            let left = try await MediaDecisionHistory.entries(using: fixture.client)
            let publication = try await fixture.client.featureCommand(for: MediaFeature.publication.scope(for: draft))
            XCTAssertTrue(left.isEmpty && publication == nil)
        }
    }

    private func publishAndDecide(_ draft: InboxEntry, scope: InstallationScope, fixture: OwnerFixture) async throws {
        fixture.device.permit(2)
        let plan = try await MediaPublication.read(fixture.client, project: "p", round: "round")
        let confirmation = try MediaPublicationConfirmation(item: draft.id.id, plan: plan)
        let review = try await MediaReview.read(fixture.client, entry: draft)
        let publicationScope = MediaFeature.publication.scope(for: draft)
        let feature = CommandFeature(scope: publicationScope, content: try JSONEncoder().encode(confirmation))
        _ = try await plan.action(review: review, client: fixture.client, inspected: review.inspection)
            .send(using: fixture.client, scope: scope, feature: feature)
        let openReview = try await MediaReview.read(fixture.client, entry: draft, checkListedTarget: false)
        let approval = MediaDecisionConfirmation(disposition: "accepted", note: "", winner: nil)
        _ = try await approval.send(review: openReview, inspected: openReview.inspection, using: fixture.client)
    }
}

@MainActor
private func withInspection(
    _ review: MediaReview,
    client: ChecklistClient,
    openingInspects: Bool = true,
    _ body: (HostedView, InspectionMarks) async throws -> Void
) async throws {
    let marks = InspectionMarks()
    let view = HostedView(InspectionSurface(targets: review.evidence, client: client, marks: marks,
                                            openingInspects: openingInspects))
    defer { view.close() }
    try await body(view, marks)
}

@MainActor @Observable
private final class InspectionMarks {
    var inspected = Set<MediaOriginal>()
}

private struct InspectionSurface: View {
    let targets: [MediaOriginal]
    let client: ChecklistClient
    @Bindable var marks: InspectionMarks
    var openingInspects = true

    var body: some View {
        OwnerInspectionView(targets: targets, client: client, inspected: $marks.inspected, openingInspects: openingInspects)
    }
}
