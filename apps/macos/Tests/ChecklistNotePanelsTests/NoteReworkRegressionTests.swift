import ChecklistNotePanels
import ChecklistTicketIntents
import Foundation
import SwiftUI
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTestFixtures
@testable import ChecklistTestViews
@testable import ChecklistTransport

@MainActor
final class NoteReworkRegressionTests: XCTestCase {
    private let project = TicketID("p")
    private let task = TicketID("t1")

    func testProductionStripKeepsItsDraftAcrossLiveChangesAndIsolatesTheNextTicket() async throws {
        let fixture = try makeTriageRecoveryFixture(committedID: Record<String>())
        try await fixture.withSession { _ in
            let provider = NoteFormProvider(client: fixture.client)
            let selection = TicketSelectionIntent(project: project, target: .triage(TicketID("g1")), revision: TicketID("1"))
            provider.select(selection)
            let first = provider.strip
            await first.restoreAndLoad(subject: .triage(WatchID("p", "g1")))
            first.updateBody("Unsent note")
            try await first.persistDraft()
            for index in 1...100 {
                provider.select(.init(project: project, target: selection.target, revision: TicketID(String(index))))
            }
            XCTAssertTrue(provider.strip === first)
            XCTAssertEqual(first.draft.body, "Unsent note")
            provider.select(.init(project: project, target: .ticket(task), revision: TicketID("1")))
            XCTAssertFalse(provider.strip === first)
            XCTAssertTrue(provider.strip.draft.body.isEmpty)
            XCTAssertNil(provider.strip.destination)
            provider.deselect()
            XCTAssertNil(provider.stripView)
            XCTAssertTrue(fixture.requests("/v1/commands/message_send").isEmpty)
        }
    }

    /// Regression (CL-917 F2): Native `DetailTriageDraft` (`{"body","destination"}`) and Shared `NoteStripDraft`
    /// round-trip cleanly on the shared `detail-triage-note:<digest>` journal for drafts and pending commands.
    func testNativeAndSharedTriageDraftsAndPendingCommandsShareWireSchema() async throws {
        let committedID = Record<String>()
        let fixture = try makeTriageRecoveryFixture(committedID: committedID)
        try await fixture.withSession { scope in
            let subject = NoteSubject.triage(WatchID("p", "g1"))
            let journal = NoteStripDraft.journal(for: subject)

            let nativeBytes = try JSONSerialization.data(withJSONObject: ["body": "Native draft", "destination": "triage-dest-1"])
            try await fixture.client.saveDraft(nativeBytes, target: journal)
            let shared = NoteStripController(client: fixture.client)
            await shared.restoreAndLoad(subject: subject)
            XCTAssertEqual(shared.draft.body, "Native draft")
            XCTAssertEqual(shared.draft.destinationToken, "triage-dest-1")

            shared.updateBody("Shared draft")
            try await shared.persistDraft()
            let rawSaved = try await fixture.client.draft(for: journal)
            let saved = try XCTUnwrap(rawSaved)
            let obj = try XCTUnwrap(JSONSerialization.jsonObject(with: saved) as? [String: String])
            XCTAssertEqual(obj, ["body": "Shared draft", "destination": "triage-dest-1"])

            fixture.device.permit(2)
            let pendingBytes = try JSONSerialization.data(withJSONObject: ["body": "Native pending", "destination": "triage-dest-1"])
            let action = try OwnerAction("message_send", project: "p", subject: journal.form, fields: [
                "triage_id": .string("g1"), "body": .string("Native pending"),
                "kind": .string("note"), "expected_destination": .string("triage-dest-1"),
            ]) {}
            guard case .pending(let pendingID) = try await action.send(
                using: fixture.client, scope: scope, feature: .init(scope: journal, content: pendingBytes)
            ) else { return XCTFail("Expected pending native triage command") }

            let recovered = try await recoverPendingNote(client: fixture.client, subject: subject, expectedID: pendingID)
            XCTAssertEqual(recovered, pendingID)
            XCTAssertEqual(fixture.requests("/v1/commands/message_send").count, 1)
        }
    }

    func testUnreceivedTriageRetryChecksTokenAndReusesOriginalAdmission() async throws {
        let sends = Record<String>()
        let tokens = Record<String>()
        let fixture = try makeTriageRecoveryFixture(committedID: sends, unreceived: tokens)
        try await fixture.withSession { _ in
            let subject = NoteSubject.triage(WatchID("p", "g1"))
            let first = NoteStripController(client: fixture.client)
            await first.restoreAndLoad(subject: subject)
            first.updateBody("Keep the original recipients")
            fixture.device.permit(4)
            guard case .pending(let id) = await first.send() else { return XCTFail("Expected dropped reply") }

            tokens.add("changed")
            let restored = NoteStripController(client: fixture.client)
            await restored.restoreAndLoad(subject: subject)
            XCTAssertNil(restored.draft.pendingDestination)
            XCTAssertEqual(restored.destination?.recipients.count, 1)
            _ = await restored.checkReceipt()
            XCTAssertEqual(sends.values, [id])
            XCTAssertEqual(restored.pendingCommandID, id)

            tokens.add("triage-dest-1")
            guard case .committed(let recovered, _) = await restored.checkReceipt() else {
                return XCTFail("Expected resend with the original verified destination")
            }
            XCTAssertEqual(recovered, id)
            XCTAssertEqual(sends.values, [id, id])
            XCTAssertEqual(fixture.requests("/v1/command-admissions").count, 1)
        }
    }

    /// Regression (CL-917 F3 + A1): After a lost reply where the server already committed the command,
    /// `checkReceipt()` recovers even after recipients change, the exact session leaves, and reload fails offline.
    func testLostReplyRecoversCommittedNoteAfterRecipientsChangeAndSessionLeaves() async throws {
        let tokenState = Record<String>()
        tokenState.add("dest-1")
        let failContext = Record<Bool>()
        let committedID = Record<String>()
        let fixture = try makeTicketRecoveryFixture(tokenState: tokenState, failContext: failContext, committedID: committedID)

        try await fixture.withSession { _ in
            let subject = NoteSubject.ticket(WatchID("p", "t1"))
            let first = NoteStripController(client: fixture.client)
            await first.restoreAndLoad(subject: subject)
            XCTAssertEqual(first.destination?.recipients.map(\.display), ["Painter"])
            XCTAssertEqual(first.destination?.summary(for: NoteStripRouting()), "To Painter")

            first.updateBody("Direct note to Painter")
            first.updateRouting(NoteStripRouting(exactSessionID: "sess-1"))
            fixture.device.permit(2)
            guard case .pending(let pendingID) = await first.send() else { return XCTFail("Expected pending after dropped reply") }

            tokenState.add("dest-2")
            let afterChange = NoteStripController(client: fixture.client)
            await afterChange.restoreAndLoad(subject: subject)
            XCTAssertEqual(afterChange.pendingCommandID, pendingID)
            XCTAssertEqual(afterChange.destination?.token, "dest-2")

            failContext.add(true)
            let recovered = try await recoverPendingNote(client: fixture.client, subject: subject, expectedID: pendingID)
            XCTAssertEqual(recovered, pendingID)
            XCTAssertEqual(fixture.requests("/v1/commands/message_send").count, 1)
        }
    }

    /// Regression (CL-917 F4): `FileManageSheet` and `NoteCorrectionSheet` keep explicit two-step confirmation on `entry == .page`.
    func testPageEntryFileManageAndNoteCorrectionKeepTwoStepConfirmation() async throws {
        let signatures = Record<Int>()
        let fixture = try makeConfirmationFixture(signatures: signatures)
        try await fixture.withSession { _ in
            let manageIntent = FileManageIntent(
                target: DisplayedRevision(project: project, id: TicketID("att-1"), revision: TicketID("2")),
                task: task, handle: TicketHandle("0123456789abcdef0123456789abcdef"), isEarlierFile: false
            )
            try await assertTwoStepConfirmation(
                FileManageSheet(intent: manageIntent, client: fixture.client, entry: .page, onDidChange: {}, close: {}),
                confirmLabel: "Sign and apply"
            )
            try await assertTwoStepConfirmation(
                NoteCorrectionSheet(
                    target: (project: project, message: TicketID("msg-own")),
                    client: fixture.client, entry: .page, onDidChange: {}, close: {}
                ),
                confirmLabel: "Sign and send"
            )
            XCTAssertEqual(signatures.values.count, 0)
        }
    }

    /// Regression (CL-917 A3): Pre-sign attachment check stops send on unlinked file; `resolveMentions()` binds & clears on edit.
    func testPreSignAttachmentVerificationAndMentionResolution() async throws {
        let body = "Looping in @Painter"
        let fixture = try makeAttachmentAndMentionsFixture(body: body)
        try await fixture.withSession { _ in
            let subject = NoteSubject.ticket(WatchID("p", "t1"))
            let controller = NoteStripController(client: fixture.client)
            await controller.restoreAndLoad(subject: subject)

            controller.updateBody("See file")
            controller.updateAttachments([NoteAttachmentItem(attachmentID: "att-1", name: "shot.png", digest: fixtureDigest, kind: "image")])
            fixture.device.permit(3)
            let blocked = await controller.send()
            XCTAssertNil(blocked)
            XCTAssertEqual(fixture.requests("/v1/commands/message_send").count, 0)
            XCTAssertFalse(controller.recipientsChanged)

            controller.updateAttachments([])
            controller.updateBody(body)
            let resolved = await controller.resolveMentions()
            XCTAssertTrue(resolved)
            XCTAssertEqual(controller.draft.activeMentionTarget, "mention-tok-9")
            XCTAssertTrue(controller.draft.requiresConfirmation)
            controller.updateBody(body + " edited")
            XCTAssertNil(controller.draft.activeMentionTarget)
        }
    }
}

private extension NoteReworkRegressionTests {
    func recoverPendingNote(client: ChecklistClient, subject: NoteSubject, expectedID: String) async throws -> String {
        let controller = NoteStripController(client: client)
        await controller.restoreAndLoad(subject: subject)
        XCTAssertEqual(controller.pendingCommandID, expectedID)
        XCTAssertEqual(controller.outcome, .uncertain(commandID: expectedID))
        guard case .committed(let id, _) = await controller.checkReceipt() else {
            XCTFail("Expected committed recovery")
            return ""
        }
        XCTAssertNil(controller.pendingCommandID)
        return id
    }

    func assertTwoStepConfirmation<V: View>(_ view: V, confirmLabel: String) async throws {
        let hosted = HostedView(view, size: CGSize(width: 520, height: 380))
        defer { hosted.close() }
        try await hosted.wait("review button") { hosted.shows("Review change") }
        XCTAssertFalse(hosted.shows(confirmLabel))
        try await hosted.press("Review change")
        try await hosted.wait("confirm controls") { hosted.shows(confirmLabel) && hosted.shows("Cancel") }
    }

    func makeTriageRecoveryFixture(committedID: Record<String>, unreceived: Record<String>? = nil) throws -> OwnerFixture {
        try OwnerFixture { request, reply, service in
            switch request.path {
            case "/v1/projects/p/triages":
                OwnerFixture.respond(reply, data: [
                    "triage": ["id": "g1", "project_id": "p", "key": "CL-T1", "name": "Wave B"],
                    "owner_note_destination": [
                        "project_id": "p", "triage_id": "g1", "writable": true, "token": unreceived?.values.last ?? "triage-dest-1",
                        "recipients": [["session_id": "sess-orch", "authorization_generation": "4", "display": "Coord", "role": "triage_orchestrator"]],
                    ],
                ])
                return true
            case "/v1/commands/message_send":
                return Self.recordAndDropSend(request, reply: reply, service: service, committedID: committedID,
                                              acceptRetry: unreceived != nil)
            default:
                if unreceived != nil, let id = committedID.values.first, request.path == "/v1/commands/\(id)" {
                    reply.json(404, ["error": ["code": "NOT_FOUND"]])
                    return true
                }
                return Self.replyRecoveredCommand(request, reply: reply, committedID: committedID, noteID: "msg-triage")
            }
        }
    }

    func makeTicketRecoveryFixture(
        tokenState: Record<String>, failContext: Record<Bool>, committedID: Record<String>
    ) throws -> OwnerFixture {
        try OwnerFixture { request, reply, service in
            let token = tokenState.values.last ?? "dest-1"
            let who = token == "dest-1" ? ("sess-1", "Painter\u{202E}") : ("sess-2", "Robin")
            switch request.path {
            case "/v1/projects/p/tickets/t1":
                OwnerFixture.respond(reply, data: ["task": ["id": "t1", "project_id": "p", "key": "CL-1", "title": "Recovery"]])
                return true
            case "/v1/projects/p/tickets/t1/context":
                if failContext.values.last == true { reply.json(503, ["error": ["code": "STORE_UNAVAILABLE"]]); return true }
                Self.respondDestination(reply, token: token, sessionID: who.0, display: who.1)
                return true
            case "/v1/commands/message_send":
                return Self.recordAndDropSend(request, reply: reply, service: service, committedID: committedID)
            default:
                return Self.replyRecoveredCommand(request, reply: reply, committedID: committedID, noteID: "msg-committed")
            }
        }
    }

    func makeConfirmationFixture(signatures: Record<Int>) throws -> OwnerFixture {
        try OwnerFixture(onPresence: { signatures.add(1) }) { request, reply, _ in
            switch request.path {
            case "/v1/queries/attachment_read":
                OwnerFixture.respond(reply, data: [
                    "id": "att-1", "project_id": "p", "task_id": "t1", "revision": 2,
                    "unlinked": false, "mode": "managed", "availability": "available", "name": "spec.png",
                ])
                return true
            case "/v1/owner/web/v1/projects/p1_70/messages/msg-own":
                OwnerFixture.respond(reply, data: ["item": [
                    "id": "msg-own", "project_id": "p", "parent": "ticket", "parent_id": "t1",
                    "is_own": true, "revision_state": NSNull(), "text": "Original note body",
                ]])
                return true
            case "/v1/projects/p/tickets/t1/context":
                Self.respondDestination(reply, token: "dest-1", sessionID: "sess-1", display: "Painter")
                return true
            default: return false
            }
        }
    }

    func makeAttachmentAndMentionsFixture(body: String) throws -> OwnerFixture {
        try OwnerFixture { request, reply, service in
            switch request.path {
            case "/v1/projects/p/tickets/t1":
                OwnerFixture.respond(reply, data: ["task": ["id": "t1", "project_id": "p", "key": "CL-1", "title": "A3"]])
                return true
            case "/v1/projects/p/tickets/t1/context":
                Self.respondDestination(reply, token: "dest-1", sessionID: "sess-1", display: "Painter")
                return true
            case "/v1/queries/attachment_read":
                OwnerFixture.respond(reply, data: [
                    "id": "att-1", "project_id": "p", "task_id": "t1", "revision": 2, "object_version": 1,
                    "sha256": fixtureDigest, "mode": "managed", "availability": "available", "unlinked": true, "name": "shot.png",
                ])
                return true
            case "/v1/commands/message_mentions_prepare":
                OwnerFixture.accept(request, using: service, reply, data: [
                    "state": "prepared", "parser": "ordinary-mentions-1",
                    "body_sha256": Data(body.utf8).ownerDigest, "mention_target": "mention-tok-9", "tokens": [],
                ])
                return true
            default: return false
            }
        }
    }

    nonisolated static func respondDestination(_ reply: LoopbackHTTPS.Reply, token: String, sessionID: String, display: String) {
        OwnerFixture.respond(reply, data: ["owner_note_destination": [
            "project_id": "p", "task_id": "t1", "writable": true, "token": token,
            "recipients": [["session_id": sessionID, "authorization_generation": "2", "display": display, "role": "holder"]],
        ]])
    }

    nonisolated static func recordAndDropSend(
        _ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, service: ScriptedService, committedID: Record<String>,
        acceptRetry: Bool = false
    ) -> Bool {
        let id = request.headers["checklist-command-id"] ?? ""
        guard service.verifiesCommand(request, projectIDInBody: true) else {
            OwnerFixture.refuseOwnerProof(reply); return true
        }
        committedID.add(id)
        if acceptRetry && committedID.values.count > 1 {
            reply.json(OwnerFixture.receipt(id, data: ["id": "msg-triage", "delivery_status": "queued"]))
        } else {
            reply.drop()
        }
        return true
    }

    nonisolated static func replyRecoveredCommand(
        _ request: LoopbackHTTPS.Request, reply: LoopbackHTTPS.Reply, committedID: Record<String>, noteID: String
    ) -> Bool {
        guard request.method == "GET", let id = committedID.values.last, request.path == "/v1/commands/\(id)" else { return false }
        reply.json(OwnerFixture.receipt(id, data: ["id": noteID, "delivery_status": "queued"]))
        return true
    }
}
