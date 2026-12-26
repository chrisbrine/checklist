@testable import ChecklistTestFixtures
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

    /// CL-817: a change of media or of a request ends the form's read, and the form reads again.
    func testAChangeDoesNotLeaveTheReviewUnopened() async throws {
        try await withHeldRead("/v1/queries/media_item_get", []) { fixture, held in
            let view = HostedView(OwnerMediaView(entry: try InboxEntry(wire(mediaEntry())), client: fixture.client, didSend: {}))
            defer { view.close() }
            for (count, family) in ["media_round", "request", "task"].enumerated() {
                try await view.wait("a held read") { held.values.count == min(count + 1, 3) }
                await fixture.client.invalidateProjections(for: [Self.change(family)])
            }
            held.values.last?()
            try await view.wait("the review") { view.isEnabled("Inspect original") }
            XCTAssertEqual(held.values.count, 3, "A task change must not end the read")
        }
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
            let marks = InspectionMarks()
            let view = HostedView(InspectionSurface(targets: review.evidence, client: fixture.client, marks: marks,
                                                    openingInspects: false))
            defer { view.close() }
            fixture.device.permit(2)
            try await view.press("Inspect original")
            try await view.wait("the explicit button") { view.isEnabled("Mark inspected") }
            XCTAssertTrue(marks.inspected.isEmpty)
            try await view.press("Mark inspected")
            try await view.wait("the explicit mark") { marks.inspected == Set(review.evidence) }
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

/// CL-814: after a relaunch the marks are gone, so both retry buttons must say what to do.
@MainActor
final class RetryAfterRelaunchTests: XCTestCase {
    private let hint = "Open each original above first: proof.txt."

    func testRetryOriginalPublicationNamesTheMissingInspection() async throws {
        let model = MediaFixture([.dropBeforeCommit])
        let fixture = try OwnerFixture(route: model.route)
        try await fixture.withSession { scope in
            let entry = try InboxEntry(wire(mediaEntry()))
            let review = try await MediaReview.read(fixture.client, entry: entry)
            let plan = try await MediaPublication.read(fixture.client, project: "p", round: "round")
            let content = try JSONEncoder().encode(MediaPublicationConfirmation(item: entry.id.id, plan: plan))
            fixture.device.permit()
            let sent = try await plan.action(review: review, client: fixture.client, inspected: review.inspection)
                .send(using: fixture.client, scope: scope,
                      feature: .init(scope: MediaFeature.publication.scope(for: entry), content: content))
            XCTAssertTrue(sent.isPending)
            try await assertOpeningEnables("Retry original publication", entry: entry, fixture: fixture)
        }
    }

    func testRetryOriginalDecisionNamesTheMissingInspection() async throws {
        let model = MediaFixture([])
        model.publicationIDs.add("already-published")
        let fixture = try OwnerFixture { request, reply, service in
            guard request.path == "/v1/commands/media_decide" else { return model.route(request, reply, service) }
            reply.drop()
            return true
        }
        try await fixture.withSession { _ in
            let entry = try InboxEntry(wire(mediaEntry(state: "open", target: "published-target")))
            let review = try await MediaReview.read(fixture.client, entry: entry)
            fixture.device.permit()
            let sent = try await MediaDecisionConfirmation(disposition: "accepted", note: "", winner: nil)
                .send(review: review, inspected: review.inspection, using: fixture.client)
            XCTAssertTrue(sent.isPending)
            try await assertOpeningEnables("Retry original decision", entry: entry, fixture: fixture)
        }
    }

    /// CL-817: "Keep selected" opens this view with Approve chosen.
    func testAChosenDispositionStillNeedsTheOpenedOriginal() async throws {
        let model = MediaFixture([])
        model.publicationIDs.add("already-published")
        let fixture = try OwnerFixture(route: model.route)
        try await fixture.withSession { _ in
            let entry = try InboxEntry(wire(mediaEntry(state: "open", target: "published-target")))
            let title = try await MediaReview.read(fixture.client, entry: entry).target.text("title") ?? "published-target"
            try await assertOpeningEnables("Sign decision for \(title)", entry: entry, fixture: fixture, choice: "accepted")
        }
    }

    /// CL-824: this Mac published the round and decided the take. Until the owner acknowledges it, the receipt stands alone, and both leave together.
    func testTheReceiptOfADecisionComesBeforeTheKeptPublication() async throws {
        let model = MediaFixture([.dropDecision]), fixture = try OwnerFixture(route: model.route)
        try await fixture.withSession { scope in
            let draft = try InboxEntry(wire(mediaEntry())), client = fixture.client
            let review = try await MediaReview.read(client, entry: draft), plan = try await MediaPublication.read(client, project: "p", round: "round")
            let content = try JSONEncoder().encode(MediaPublicationConfirmation(item: draft.id.id, plan: plan))
            fixture.device.permit(2)
            _ = try await plan.action(review: review, client: client, inspected: review.inspection)
                .send(using: client, scope: scope, feature: .init(scope: MediaFeature.publication.scope(for: draft), content: content))
            let published = try await MediaReview.read(client, entry: draft, checkListedTarget: false)
            _ = try await MediaDecisionConfirmation(disposition: "accepted", note: "", winner: nil)
                .send(review: published, inspected: published.inspection, using: client)
            let kept = try await MediaDecisionHistory.entries(using: client), told = Record<Bool>()
            let view = HostedView(ScrollView { OwnerMediaView(entry: kept[0], client: client, didSend: { told.add(true) }) })
            defer { view.close() }
            try await view.wait("the receipt alone") { view.isEnabled("Acknowledge receipt") && !view.texts.contains { $0.hasPrefix("Sign decision") } }
            XCTAssertTrue(told.values.isEmpty, "The list knows this receipt")
            try await view.press("Acknowledge receipt")
            try await view.wait("the told list") { told.values.count == 1 }
            let left = try await MediaDecisionHistory.entries(using: client), publication = try await client.featureCommand(for: MediaFeature.publication.scope(for: draft))
            XCTAssertTrue(left.isEmpty)
            XCTAssertNil(publication)
        }
    }

    private func assertOpeningEnables(_ button: String, entry: InboxEntry, fixture: OwnerFixture, choice: String = "") async throws {
        let view = HostedView(ScrollView {
            OwnerMediaView(entry: entry, client: fixture.client, didSend: {}, preferredDisposition: choice)
        })
        defer { view.close() }
        try await view.wait("the reason above “\(button)”") { view.shows(hint) && view.shows(button) }
        XCTAssertFalse(view.isEnabled(button))
        fixture.device.permit(2)
        try await view.press("Inspect original")
        try await view.wait("an enabled “\(button)”") { view.isEnabled(button) }
        XCTAssertFalse(view.shows(hint))
    }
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
