@testable import ChecklistNeedsYou
@testable import ChecklistTestFixtures
import ChecklistTestViews
import SwiftUI
import XCTest
@testable import ChecklistApp
@testable import ChecklistOwner
@testable import ChecklistTransport

/// CL-856: the main window bar ("Awaiting N command receipts") and Needs You answers end pending media decisions
/// only on Checklist server proof for a deleted round or an expired 410 receipt.
@MainActor
final class MediaPendingBarTests: XCTestCase {
    private let deletedSentence = "The round was deleted. The server does not have your last decision."
    private let expiredSentence = "The server received your last decision, but its receipt has expired."

    func testDeletedRoundAndExpiredReceiptEndPendingInMainWindowBarAndNeedsYou() async throws {
        try await assertBarAndInbox(loss: .request, expected: deletedSentence) { $0.roundMode.add(.deleted) }
        try await assertBarAndInbox(loss: .reply, expected: expiredSentence) { $0.receiptMode.add(.expired) }
    }

    private func sendPending(_ loss: BarNetwork.Loss, network: BarNetwork, fixture: OwnerFixture) async throws -> OwnerResult {
        let entry = try InboxEntry(wire(mediaEntry(state: "open", target: "published-target")))
        let review = try await MediaReview.read(fixture.client, entry: entry)
        fixture.device.permit(4)
        network.loss.add(loss)
        let sent = try await MediaDecisionConfirmation(disposition: "accepted", note: "", winner: nil)
            .send(review: review, inspected: review.inspection, using: fixture.client)
        XCTAssertTrue(sent.isPending)
        return sent
    }

    private func assertBarAndInbox(
        loss: BarNetwork.Loss, expected: String, trigger: (BarNetwork) -> Void
    ) async throws {
        let network = BarNetwork(), fixture = try OwnerFixture(route: network.route)
        try await fixture.withSession { _ in
            _ = try await sendPending(loss, network: network, fixture: fixture)
            await fixture.client.close()

            let resumed = try await fixture.reopen()
            let inbox = OwnerInboxModel(), connection = ConnectionModel(windowSmoke: true, client: resumed)
            inbox.showReceipts(true); connection.inbox = inbox; connection.streamStatus = .current
            let bar = hostBar(connection: connection, client: resumed)
            defer { bar.close() }
            await connection.reconcilePending(resumed)
            XCTAssertEqual(connection.pendingCount, 1)
            try await bar.wait("bar") { bar.shows("Awaiting 1 command receipts") && bar.isEnabled("Check status") }
            try await inbox.read(using: resumed)
            XCTAssertEqual(inbox.mediaHistory.map(\.title), ["Media decision · selected"])

            for fault in [BarNetwork.Fault.offline, .foreignRound404, .foreignCommand404, .foreignCommand410] {
                network.fault.add(fault)
                await connection.reconcilePending(resumed)
                XCTAssertEqual(connection.pendingCount, 1, "Fault \(fault) must keep pending count")
                XCTAssertNil(connection.pendingNotice, "Fault \(fault) must show no ended notice")
            }
            network.fault.add(nil); trigger(network)
            try await bar.press("Check status")
            try await bar.wait("ended bar") { !bar.shows("Awaiting 1 command receipts") && bar.shows(expected) }
            try await bar.press("Dismiss")
            try await bar.wait("dismissed") { !bar.shows(expected) }
            try await inbox.read(using: resumed)
            let remaining = try await resumed.pendingCommandIDs()
            XCTAssertTrue(inbox.mediaHistory.isEmpty && remaining.isEmpty)
            await resumed.close()
        }
    }

    private func hostBar(connection: ConnectionModel, client: ChecklistClient) -> HostedView {
        HostedView(VStack {
            WorkspacePendingBar(connection: connection) { Task { await connection.reconcilePending(client) } }
            Text("Main window")
        })
    }

    func testRetiringDecisionInViewAndRefreshRoundUpdateBarCount() async throws {
        let network = BarNetwork(), fixture = try OwnerFixture(route: network.route)
        try await fixture.withSession { _ in
            let sent = try await sendPending(.request, network: network, fixture: fixture)
            let connection = ConnectionModel(windowSmoke: true, client: fixture.client)
            await connection.reconcilePending(fixture.client)
            XCTAssertEqual(connection.pendingCount, 1)

            network.fault.add(.foreignRound404)
            let foreignNotice = await OwnerResult.reconcileMissingRound(project: "p", roundID: "round", using: fixture.client)
            XCTAssertNil(foreignNotice)
            XCTAssertEqual(connection.pendingCount, 1)

            network.fault.add(nil); network.roundMode.add(.deleted)
            let notice = await OwnerResult.reconcileMissingRound(project: "p", roundID: "round", using: fixture.client)
            XCTAssertEqual(notice, deletedSentence)
            for _ in 0..<40 where connection.pendingCount != 0 { try await Task.sleep(for: .milliseconds(10)) }
            XCTAssertEqual(connection.pendingCount, 0)
            XCTAssertEqual(MediaDecisionIssue.ended(for: sent.id), .roundDeleted)
        }
    }

    /// A same-session lost decision arms ConnectionModel.pendingCount without a restart, and an SSE invalidation
    /// automatically ends both the main window bar and an already-open Needs You form without pressing Check receipt.
    func testSameSessionLostDecisionAndOpenNeedsYouFormEndAutomaticallyOnSSE() async throws {
        try await assertOpenNeedsYouEndsOnSSE(loss: .request, expected: deletedSentence) { $0.roundMode.add(.deleted) }
        try await assertOpenNeedsYouEndsOnSSE(loss: .reply, expected: expiredSentence) {
            $0.roundMode.add(.deleted); $0.receiptMode.add(.expired)
        }
    }

    private func assertOpenNeedsYouEndsOnSSE(
        loss: BarNetwork.Loss, expected: String, trigger: (BarNetwork) -> Void
    ) async throws {
        let network = BarNetwork(), fixture = try OwnerFixture(route: network.route)
        try await fixture.withSession { _ in
            let inbox = OwnerInboxModel(), connection = ConnectionModel(windowSmoke: true, client: fixture.client)
            inbox.showReceipts(true); connection.inbox = inbox; connection.streamStatus = .current
            XCTAssertEqual(connection.pendingCount, 0)

            let entry = try InboxEntry(wire(mediaEntry(state: "open", target: "published-target")))
            let desk = MediaRoundDesk.of(fixture.client, .init("p", "round"))
            let state = desk.state(entry)
            try await desk.refresh(state)
            let review = try XCTUnwrap(state.review)
            fixture.device.permit(4); network.loss.add(loss)
            let choice = MediaDecisionConfirmation(disposition: "accepted", note: "", winner: nil)
            await desk.decide(choice, on: review, Set(review.evidence), in: state)
            let form = HostedView(MediaReceiptDetail(entry: entry, client: fixture.client, didSend: {}))
            defer { form.close() }
            try await form.wait("open pending") { form.shows("Decision pending") && connection.pendingCount == 1 }

            network.loss.add(nil); trigger(network)
            let event = ResourceInvalidation(id: UUID().uuidString, projectID: "p", entityID: "round", entityKind: "media_round",
                                             kind: "deleted", revision: 12, occurredAt: nil, delivery: nil)
            connection.schedulePendingReconcile(for: fixture.client, changes: [event])
            try await form.wait("ended via SSE") {
                form.shows(expected) && !form.shows("Decision pending") && connection.pendingCount == 0 && connection.pendingNotice == expected
            }
            XCTAssertFalse(form.shows("Complete the selected action and check its requirements.") || form.shows("Request refused · NOT_FOUND"))
            let left = try await fixture.client.pendingCommandIDs()
            XCTAssertTrue(left.isEmpty)
        }
    }
}

private final class BarNetwork: @unchecked Sendable {
    enum Loss { case request, reply }
    enum RoundMode { case open, deleted }
    enum ReceiptMode { case pending, expired }
    enum Fault { case offline, foreignRound404, foreignCommand404, foreignCommand410 }

    let loss = Record<Loss?>(), roundMode = Record<RoundMode>(), receiptMode = Record<ReceiptMode>(), fault = Record<Fault?>()
    private let base = MediaFixture([]), recorded = Record<String>()

    init() { base.publicationIDs.add("already-published") }

    func route(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        let activeFault = fault.values.last ?? nil
        if activeFault == .offline { reply.json(503, ["error": ["code": "STORE_UNAVAILABLE"]]); return true }
        if request.path == "/v1/queries/media_round_header", replyRoundHeader(activeFault, reply) { return true }
        if request.path == "/v1/queries/media_item_get", roundMode.values.last == .deleted {
            reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: ["Cache-Control": "no-store"]); return true
        }
        if request.path == "/v1/commands/media_decide", replyDecisionPost(request, reply) { return true }
        if request.path.hasPrefix("/v1/commands/"), request.method == "GET" { return replyCommandReceipt(request, activeFault, reply) }
        return base.route(request, reply, service)
    }

    private func replyRoundHeader(_ activeFault: Fault?, _ reply: LoopbackHTTPS.Reply) -> Bool {
        if activeFault == .foreignRound404 { reply.json(404, ["error": ["code": "NOT_FOUND"]]); return true }
        if roundMode.values.last == .deleted {
            reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: ["Cache-Control": "no-store"]); return true
        }
        return false
    }

    private func replyDecisionPost(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        let id = request.headers["checklist-command-id"] ?? ""
        if loss.values.last == .reply { recorded.add(id) }
        guard loss.values.last != nil else { return false }
        reply.json(503, ["error": ["code": "STORE_UNAVAILABLE"]])
        return true
    }

    private func replyCommandReceipt(_ request: LoopbackHTTPS.Request, _ activeFault: Fault?, _ reply: LoopbackHTTPS.Reply) -> Bool {
        let id = String(request.path.split(separator: "/").last ?? "")
        if activeFault == .foreignCommand404 { reply.json(404, ["error": ["code": "NOT_FOUND"]]); return true }
        if activeFault == .foreignCommand410 { reply.json(410, ["error": ["code": "COMMAND_RESULT_EXPIRED"]]); return true }
        guard recorded.values.contains(id) else {
            reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: ["Cache-Control": "no-store"]); return true
        }
        if receiptMode.values.last == .expired {
            reply.json(410, ["error": ["code": "COMMAND_RESULT_EXPIRED"]], headers: ["Cache-Control": "no-store"]); return true
        }
        reply.json(202, ["command_id": id, "command_outcome": "accepted", "operation_id": UUID().uuidString.lowercased()],
                   headers: ["Cache-Control": "no-store"])
        return true
    }
}
