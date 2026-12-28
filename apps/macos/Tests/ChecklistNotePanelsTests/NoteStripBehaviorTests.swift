import ChecklistNotePanels
import ChecklistTicketIntents
import Foundation
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTestFixtures
@testable import ChecklistTestViews
@testable import ChecklistTransport

@MainActor
final class NoteStripBehaviorTests: XCTestCase {
    private let project = TicketID("p")
    private let task = TicketID("t1")

    func testTicketAndTriageIgnoreSendWhileTheSignedReplyIsHeld() async throws {
        let held = HeldReplies()
        let signatures = Record<Int>()
        let fixture = try makeStripFixture(tokenState: Record(), signatures: signatures, dropFirstSend: false, held: held)
        try await fixture.withSession { _ in
            let subjects: [NoteSubject] = [.ticket(WatchID("p", "t1")), .triage(WatchID("p", "g1"))]
            for (offset, subject) in subjects.enumerated() {
                let strip = NoteStripController(client: fixture.client)
                await strip.restoreAndLoad(subject: subject)
                strip.updateBody("Only one delivery")
                fixture.device.permit()
                let first = try await held.whileHeld({ await strip.send() }) {
                    let repeated = await strip.send()
                    XCTAssertNil(repeated)
                    let pending = try await fixture.client.pendingCommandIDs()
                    XCTAssertEqual(pending.count, 1)
                }
                let request = try XCTUnwrap(fixture.requests("/v1/commands/message_send").last)
                let id = try XCTUnwrap(request.headers["checklist-command-id"])
                guard case .committed(let committed, _) = first else { return XCTFail("Missing receipt") }
                XCTAssertEqual(committed, id)
                XCTAssertEqual(signatures.values.count, offset + 1)
                XCTAssertEqual(fixture.requests("/v1/command-admissions").count, offset + 1)
                XCTAssertEqual(fixture.requests("/v1/commands/message_send").count, offset + 1)
                XCTAssertEqual(strip.draft.body, "")
            }
        }
    }

    /// Proof 1 (CL-917): A changed receiver stops the send with zero signed commands and updates displayed recipients.
    func testChangedReceiverStopsSendAndUpdatesDisplayedRecipients() async throws {
        let tokenState = Record<String>()
        tokenState.add("dest-1")
        let signatures = Record<Int>()
        let fixture = try makeStripFixture(tokenState: tokenState, signatures: signatures, dropFirstSend: false)

        try await fixture.withSession { _ in
            let controller = NoteStripController(client: fixture.client)
            let subject = NoteSubject.ticket(WatchID("p", "t1"))
            await controller.restoreAndLoad(subject: subject)
            controller.select(TicketSelectionIntent(project: project, target: .ticket(task), revision: TicketID("5")))
            await controller.restoreAndLoad(subject: subject)
            controller.updateBody("Hold release until review finishes")
            XCTAssertEqual(controller.destination?.recipients.map(\.display), ["Painter"])

            // Receiver changes on the server before the owner presses Send.
            tokenState.add("dest-2")
            fixture.device.permit(2)
            let blocked = await controller.send()
            XCTAssertNil(blocked, "Changed receiver MUST stop the send")
            XCTAssertEqual(fixture.requests("/v1/commands/message_send").count, 0, "Zero message_send commands allowed")
            XCTAssertEqual(signatures.values.count, 0, "Zero signatures allowed when receiver changed")
            XCTAssertTrue(controller.recipientsChanged)
            XCTAssertEqual(controller.destination?.recipients.map(\.display), ["Robin"])
            XCTAssertEqual(controller.draft.body, "Hold release until review finishes", "Draft kept intact")

            // After owner explicitly confirms the new recipients, sending succeeds once.
            controller.confirmCurrentRecipients()
            let sent = await controller.send()
            guard case .committed = sent else { return XCTFail("Expected committed note after recipient confirmation") }
            XCTAssertEqual(fixture.requests("/v1/commands/message_send").count, 1)
            XCTAssertEqual(fixture.requests("/v1/commands/message_send").first?.fields["expected_destination"] as? String, "dest-2")
        }
    }

    /// Proof 2 (CL-917): A lost reply keeps the exact command ID so Check receipt produces exactly ONE note.
    func testLostReplyProducesExactlyOneNoteOnCheckReceipt() async throws {
        let tokenState = Record<String>()
        tokenState.add("dest-1")
        let fixture = try makeStripFixture(tokenState: tokenState, signatures: Record<Int>(), dropFirstSend: true)

        try await fixture.withSession { _ in
            let subject = NoteSubject.ticket(WatchID("p", "t1"))
            let controller = NoteStripController(client: fixture.client)
            controller.select(TicketSelectionIntent(project: project, target: .ticket(task), revision: TicketID("5")))
            await controller.restoreAndLoad(subject: subject)
            controller.updateBody("Only one note may be recorded")

            fixture.device.permit(3)
            let first = await controller.send()
            guard case .pending(let pendingID) = first else { return XCTFail("Expected uncertain pending outcome") }
            XCTAssertEqual(controller.pendingCommandID, pendingID)
            XCTAssertEqual(controller.outcome, .uncertain(commandID: pendingID))

            // Reloading the strip restores the pending command without auto-retrying.
            let reloaded = NoteStripController(client: fixture.client)
            reloaded.select(TicketSelectionIntent(project: project, target: .ticket(task), revision: TicketID("5")))
            await reloaded.restoreAndLoad(subject: subject)
            XCTAssertEqual(reloaded.pendingCommandID, pendingID)
            XCTAssertEqual(fixture.requests("/v1/commands/message_send").count, 1, "Reload must not auto-check")

            // Explicit Check receipt resends the exact same command ID and settles once.
            let recovered = await reloaded.checkReceipt()
            guard case .committed(let committedID, _) = recovered else { return XCTFail("Expected recovery commit") }
            XCTAssertEqual(committedID, pendingID)
            let sentIDs = Set(fixture.requests("/v1/commands/message_send").compactMap { $0.headers["checklist-command-id"] })
            XCTAssertEqual(sentIDs, [pendingID], "Lost reply + Check receipt must produce ONE command ID (one note)")
            XCTAssertNil(reloaded.pendingCommandID)
            XCTAssertEqual(reloaded.draft.body, "")
        }
    }

    /// Proof 3 (CL-917): An unsent draft survives reload, connection drop, and app restart (`fixture.reopen`).
    func testDraftSurvivesReloadDropAndRestart() async throws {
        let tokenState = Record<String>()
        tokenState.add("dest-1")
        let fixture = try makeStripFixture(tokenState: tokenState, signatures: Record<Int>(), dropFirstSend: false)

        try await fixture.withSession { _ in
            let subject = NoteSubject.ticket(WatchID("p", "t1"))
            let item = NoteAttachmentItem(attachmentID: "att-1", name: "shot.png", digest: fixtureDigest, kind: "image")
            let first = NoteStripController(client: fixture.client)
            first.select(TicketSelectionIntent(project: project, target: .ticket(task), revision: TicketID("5")))
            await first.restoreAndLoad(subject: subject)
            first.updateBody("Unsent note survives reload and restart")
            first.updateRouting(NoteStripRouting(audience: "holder"))
            first.updateAttachments([item])
            try await first.persistDraft()
            first.deselect()

            // Reload within same session.
            let afterReload = NoteStripController(client: fixture.client)
            await afterReload.restoreAndLoad(subject: subject)
            XCTAssertEqual(afterReload.draft.body, "Unsent note survives reload and restart")
            XCTAssertEqual(afterReload.draft.routing.audience, "holder")
            XCTAssertEqual(afterReload.draft.attachments, [item])

            // App restart: brand-new ChecklistClient over the same durable vault.
            let restartedClient = try await fixture.reopen()
            let stream = try await fixture.startStream(restartedClient)
            defer { stream.cancel() }
            let afterRestart = NoteStripController(client: restartedClient)
            await afterRestart.restoreAndLoad(subject: subject)
            XCTAssertEqual(afterRestart.draft.body, "Unsent note survives reload and restart")
            XCTAssertEqual(afterRestart.draft.routing.audience, "holder")
            XCTAssertEqual(afterRestart.draft.attachments, [item])
            await restartedClient.close()
        }
    }

    /// Proof 4 (CL-917): Shared and Native build exact matching arguments for every case in `Tests/Shared/note-cases.json`.
    func testSharedNoteCasesMatchExactSignedArguments() async throws {
        let file = URL(filePath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent()
            .appending(path: "Shared/note-cases.json")
        let data = try Data(contentsOf: file)
        let root = try JSONDecoder().decode(WatchValue.self, from: data)
        let dest = root["destination"]
        let recipients = try dest.requireArray("recipients").map(NoteRecipient.init)
        let ticketDest = NoteDestination(subject: .ticket(WatchID("proj-demo", "task-1")),
                                         token: try dest.requiredText("token"), recipients: recipients)
        let triageDest = NoteDestination(subject: .triage(WatchID("proj-demo", "triage-1")),
                                         token: try dest.requiredText("token"), recipients: recipients)
        let cases = try root.requireArray("cases")
        XCTAssertEqual(cases.count, 15)
        let held = HeldReplies()
        let fixture = try noteCasesFixture(destination: dest, held: held)
        try await fixture.withSession { scope in
            for entry in cases {
                let subject = try entry.requiredText("subject")
                let action = try buildCaseAction(subject: subject, input: entry["input"], client: fixture.client,
                                                 destination: subject == "triage" ? triageDest : ticketDest)
                XCTAssertEqual(action.intent.method, entry["method"].string)
                let arguments = try JSONDecoder().decode(WatchValue.self, from: action.intent.arguments)
                XCTAssertEqual(arguments.fields.filter { $0.key != "project_id" }, entry["expected"].fields,
                               entry["name"].string ?? "")
                try await checkHeldAction(action, fixture: fixture, scope: scope, held: held)
            }
            let mentions = try NoteCommandBuilder.prepareMentionsAction(
                destination: ticketDest, body: "Ask @Painter", client: fixture.client
            )
            try await checkHeldAction(mentions, fixture: fixture, scope: scope, held: held)
        }
    }

    private func makeStripFixture(
        tokenState: Record<String>,
        signatures: Record<Int>,
        dropFirstSend: Bool,
        held: HeldReplies = HeldReplies()
    ) throws -> OwnerFixture {
        let attempts = Record<Int>()
        return try OwnerFixture(onPresence: { signatures.add(1) }) { request, reply, service in
            let currentToken = tokenState.values.last ?? "dest-1"
            let display = currentToken == "dest-1" ? "Painter" : "Robin"
            let sessionID = currentToken == "dest-1" ? "sess-1" : "sess-2"
            if request.path == "/v1/projects/p/triages" {
                OwnerFixture.respond(reply, data: [
                    "triage": ["id": "g1", "project_id": "p", "key": "CL-T1", "name": "Release"],
                    "owner_note_destination": [
                        "project_id": "p", "triage_id": "g1", "writable": true, "token": "triage-current",
                        "recipients": [["session_id": "coordinator", "authorization_generation": "1",
                                        "display": "Coordinator", "role": "triage_orchestrator"]],
                    ],
                ])
                return true
            }
            if request.path == "/v1/projects/p/tickets/t1" {
                OwnerFixture.respond(reply, data: ["task": ["id": "t1", "project_id": "p", "key": "CL-1", "title": "Note test"]])
                return true
            }
            if request.path == "/v1/projects/p/tickets/t1/context" {
                OwnerFixture.respond(reply, data: ["owner_note_destination": [
                    "project_id": "p", "task_id": "t1", "writable": true, "token": currentToken,
                    "recipients": [["session_id": sessionID, "authorization_generation": "2", "display": display, "role": "holder"]],
                ]])
                return true
            }
            if request.path == "/v1/commands/message_send" {
                attempts.add(1)
                if dropFirstSend && attempts.values.count == 1 {
                    reply.json(503, ["error": ["code": "TEMPORARY_UNAVAILABLE"]])
                    return true
                }
                held.answer {
                    OwnerFixture.accept(request, using: service, reply, data: ["id": "msg-new", "delivery_status": "queued"])
                }
                return true
            }
            return false
        }
    }
}

private extension NoteStripBehaviorTests {
    func noteCasesFixture(destination: WatchValue, held: HeldReplies) throws -> OwnerFixture {
        let data = try JSONEncoder().encode(destination)
        return try OwnerFixture { request, reply, service in
            switch request.path {
            case "/v1/projects/proj-demo/tickets/task-1/context", "/v1/projects/proj-demo/triages":
                guard var dest = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return false }
                dest["writable"] = true
                OwnerFixture.respond(reply, data: ["owner_note_destination": dest])
            case "/v1/queries/attachment_read":
                OwnerFixture.respond(reply, data: [
                    "id": "att-1", "project_id": "proj-demo", "task_id": "task-1", "mode": "managed",
                    "sha256": String(repeating: "a", count: 64), "availability": "available", "unlinked": false,
                ])
            case "/v1/commands/message_send", "/v1/commands/attachment_update", "/v1/commands/message_mentions_prepare":
                held.answer { Self.acceptNoteAction(request, reply, service) }
            default: return false
            }
            return true
        }
    }

    nonisolated static func acceptNoteAction(
        _ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService
    ) {
        // The wire carries an object. The signed message covers its canonical JSON string.
        guard let content = request.fields["content"] as? [String: Any] else {
            return OwnerFixture.accept(request, using: service, reply, data: ["recorded": true])
        }
        var args = request.fields
        args.removeValue(forKey: "project_id")
        guard let data = try? JSONSerialization.data(withJSONObject: content, options: [.sortedKeys, .withoutEscapingSlashes]),
              let id = request.headers["checklist-command-id"] else { return OwnerFixture.refuseOwnerProof(reply) }
        args["content"] = String(decoding: data, as: UTF8.self)
        guard service.verifiesCommand(request, projectIDInBody: true, normalizedArguments: args) else {
            return OwnerFixture.refuseOwnerProof(reply)
        }
        reply.json(OwnerFixture.receipt(id, data: ["recorded": true]))
    }

    func checkHeldAction(
        _ action: OwnerAction, fixture: OwnerFixture, scope: InstallationScope, held: HeldReplies
    ) async throws {
        let path = "/v1/commands/" + action.intent.method
        let count = fixture.requests(path).count
        let admissions = fixture.requests("/v1/command-admissions").count
        fixture.device.permit()
        let result = try await held.whileHeld({ try await action.send(using: fixture.client, scope: scope) }) {
            let pending = try await fixture.client.pendingCommandIDs()
            XCTAssertEqual(pending.count, 1)
            let repeated = try await action.send(using: fixture.client, scope: scope)
            XCTAssertEqual(repeated, .pending(try XCTUnwrap(pending.first)))
        }
        guard case .committed(let id, _) = result else { return XCTFail(path) }
        let sent = try XCTUnwrap(fixture.requests(path).last)
        XCTAssertEqual(sent.headers["checklist-command-id"], id)
        XCTAssertEqual(try wire(sent.fields), try JSONDecoder().decode(WatchValue.self, from: action.intent.arguments))
        XCTAssertEqual(fixture.requests(path).count, count + 1, path)
        XCTAssertEqual(fixture.requests("/v1/command-admissions").count, admissions + 1, path)
    }

    func buildCaseAction(
        subject: String, input: WatchValue, client: ChecklistClient, destination: NoteDestination
    ) throws -> OwnerAction {
        if subject == "attachment" {
            let id = try input.requiredText("attachment_id")
            let fields = try NoteFormProvider.attachmentUpdateFields(
                attachmentID: id,
                expectedRevision: try input.requiredRevision("expected_revision"),
                action: try input.requiredText("action"),
                description: input["description"].string
            )
            return try OwnerAction("attachment_update", project: "proj-demo", subject: id, fields: fields) {}
        }
        let attachments = input["attachments"].array.compactMap { row -> NoteAttachmentItem? in
            guard let id = row["attachment_id"].string, let name = row["name"].string,
                  let digest = row["digest"].string, let kind = row["kind"].string else { return nil }
            return NoteAttachmentItem(attachmentID: id, name: name, digest: digest, kind: kind)
        }
        let routing = NoteStripRouting(
            audience: input["audience"].string,
            exactSessionID: input["exact_session_id"].string,
            direction: input["direction"].bool ?? false,
            correctionOf: input["correction_of"].string,
            retraction: input["retraction"].bool ?? false
        )
        let spec = NoteCommandSpec(body: try input.requiredText("body"), routing: routing,
                                   mentionTarget: input["mention_target"].string, attachments: attachments)
        return try NoteCommandBuilder.buildAction(destination: destination, spec: spec, subjectKey: subject, client: client)
    }
}
