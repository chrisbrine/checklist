import Foundation
import XCTest
@testable import ChecklistApp
@testable import ChecklistOwner
@testable import ChecklistTransport

final class T3TicketTests: XCTestCase, @unchecked Sendable {
    let id = WatchID("p", "t")

    func testT3RejectsByteDistinctTaskAndHostIdentities() throws {
        var task = try XCTUnwrap(ticketRecord(t3: t3Facet())["task"] as? [String: Any])
        task["id"] = "health-e\u{301}"
        let preview = try T3Ticket(id: WatchID("p", "health-é"), ticket: wire(task))
        XCTAssertNil(preview.binding)
        XCTAssertNil(preview.site)

        let expected = T3ExpectedStart(machine: "host", project: "health-é", environment: "env")
        let result = try wire(["state": "started", "machine_id": "host", "t3_project_id": "health-e\u{301}",
                               "environment_id": "env", "thread_id": "thread"])
        XCTAssertNil(expected.startedThread(result))
    }

    func testPreviewDigestAndVerifiedNavigation() throws {
        var values = t3Binding()
        values["workspace_identity"] = "volume:/p/é/\"x\"/\\/\u{000B}"
        XCTAssertEqual(try T3Binding.digest(of: values), "14dc5e1b558c389adf1e337ba0941d01bc1b1c6383211e3f8a6cb0392d316b66")

        let url = "https://t3.fixture.invalid/threads/env/thread"
        let verified = ["environment_id": "env", "thread_id": "thread", "link": url]
        let good = try T3Ticket(id: id, ticket: wire(ticketRecord(t3: t3Facet(link: verified)))["task"])
        XCTAssertEqual(good.thread?.absoluteString, url)
        XCTAssertEqual(good.binding?.expected.environment, "env")
        let wrongTicket = try T3Ticket(id: WatchID("q", "t"),
                                       ticket: wire(ticketRecord(t3: t3Facet(link: verified)))["task"])
        XCTAssertNil(wrongTicket.thread)
        XCTAssertNil(wrongTicket.binding)
        for unsafe in [
            "https://foreign.fixture.invalid/threads/env/thread", url + "?token=mock",
            "https://person@t3.fixture.invalid/threads/env/thread", url + "2",
            "https://t3.fixture.invalid/threads/other/thread",
        ] {
            let ids = ["environment_id": "env", "thread_id": "thread", "link": unsafe]
            let ticket = try T3Ticket(id: id, ticket: wire(ticketRecord(t3: t3Facet(link: ids)))["task"])
            XCTAssertNil(ticket.thread)
            XCTAssertEqual(ticket.site?.absoluteString, "https://t3.fixture.invalid")
        }
        let site = try T3Ticket(id: id, ticket: wire(ticketRecord(t3: t3Facet()))["task"])
        XCTAssertNil(site.thread)
        XCTAssertNotNil(site.site)

        var badDigest = t3Facet()
        badDigest["start_preview"] = ["binding": t3Binding(), "binding_digest": String(repeating: "a", count: 64)]
        let malformed = try T3Ticket(id: id, ticket: wire(ticketRecord(t3: badDigest))["task"])
        XCTAssertNil(malformed.binding)
        let closed = try T3Ticket(id: id, ticket: wire(ticketRecord(status: "done", t3: t3Facet()))["task"])
        XCTAssertNil(closed.binding)
    }

    func testT3StartUsesPreviewDigestAndRecoversLostReplyWithoutAnotherStart() async throws {
        let launched = Record<String>()
        let expected = t3Binding()
        let digest = try T3Binding.digest(of: expected)
        let result = [
            "state": "started", "machine_id": "host", "t3_project_id": "t3-project",
            "environment_id": "env", "thread_id": "host-returned",
        ]
        let fixture = try OwnerFixture { request, reply, service in
            switch request.path {
            case "/v1/projects/p/tickets/t":
                OwnerFixture.respond(reply, data: ticketRecord(t3: t3Facet()))
            case "/v1/commands/t3_thread_start":
                guard let command = request.headers["checklist-command-id"],
                      service.verifiesCommand(request, projectIDInBody: true) else {
                    OwnerFixture.refuseOwnerProof(reply)
                    return true
                }
                guard request.fields["binding_digest"] as? String == digest else {
                    reply.json(412, OwnerFixture.receipt(command, data: [:], code: "TARGET_CHANGED"))
                    return true
                }
                launched.add(command)
                reply.drop()
            default:
                guard let command = launched.values.last, request.path == "/v1/commands/" + command else { return false }
                reply.json(OwnerFixture.receipt(command, data: result))
            }
            return true
        }
        try await fixture.withSession { scope in
            let client = fixture.client
            let original = try await AgentTicket.read(id, using: client)
            let shown = T3Ticket(id: id, ticket: original)
            let binding = try XCTUnwrap(shown.binding)
            let draft = T3Ticket.draft(for: id)
            fixture.device.permit()
            let action = try shown.action(using: client)
            let sent = try await action.send(using: client, scope: scope,
                                             feature: .init(scope: draft, content: JSONEncoder().encode(binding.expected)))
            guard case .pending(let command) = sent else { return XCTFail("Expected pending after dropped reply") }
            let feature = try await client.featureCommand(for: draft)
            XCTAssertEqual(feature?.id, command)
            let recovered = try await OwnerResult.recoverFeature(command, target: draft, using: client)
            guard case .committed(let recoveredID, let data) = recovered else { return XCTFail("Expected host result") }
            XCTAssertEqual(recoveredID, command)
            XCTAssertEqual(binding.expected.startedThread(data), "host-returned")
            let malformed = try wire(["state": "started", "machine_id": "host", "t3_project_id": "other",
                                      "environment_id": "env", "thread_id": "host-returned"])
            XCTAssertNil(binding.expected.startedThread(malformed))
            XCTAssertNil(shown.thread)

            try assertStartRequest(fixture, launched: launched, command: command, digest: digest)
            let refreshed = try await AgentTicket.read(id, using: client)
            for invariant in ["planned_assignee", "active_attempt_id", "triage_id"] {
                XCTAssertEqual(refreshed[invariant], original[invariant])
            }
        }
    }

    private func assertStartRequest(
        _ fixture: OwnerFixture, launched: Record<String>, command: String, digest: String
    ) throws {
        let requests = fixture.requests("/v1/commands/t3_thread_start")
        let start = try XCTUnwrap(requests.first)
        XCTAssertEqual(requests.count, 1)
        XCTAssertEqual(launched.values, [command])
        XCTAssertEqual(Set(start.fields.keys),
                       ["project_id", "task_id", "expected_revision", "machine_id", "t3_project_id", "binding_digest"])
        XCTAssertEqual(start.fields["expected_revision"] as? Int64, 5)
        XCTAssertEqual(start.fields["binding_digest"] as? String, digest)
    }

    func testEveryChangedBindingRequiresANewPreviewAndSignature() async throws {
        let alterations = [
            "environment_id": "env-new", "workspace_identity": "volume:/elsewhere",
            "provider": "claude", "provider_instance_id": "instance-new", "model": "model-new",
            "machine_id": "host-new", "t3_project_id": "project-new",
        ]
        let current = Record<[String: String]>()
        let afterPresence = Record<[String: String]>()
        let launches = Record<String>()
        current.add(t3Binding())
        let fixture = try OwnerFixture(onPresence: {
            if let changed = afterPresence.values.last { current.add(changed) }
        }) { request, reply, service in
            Self.routeChangedBinding(request, reply, service, current: current, launches: launches)
        }

        try await fixture.withSession { scope in
            let client = fixture.client
            for (field, changedValue) in alterations.sorted(by: { $0.key < $1.key }) {
                var changed = t3Binding()
                changed[field] = changedValue
                current.add(t3Binding())
                let original = try await AgentTicket.read(id, using: client)
                let shown = T3Ticket(id: id, ticket: original)
                let action = try shown.action(using: client)
                let earlierStarts = launches.values.count

                current.add(changed)
                do {
                    _ = try await action.send(using: client, scope: scope)
                    XCTFail("Expected pre-admission refusal for \(field)")
                } catch WatchIssue.changed {}

                current.add(t3Binding())
                afterPresence.add(changed)
                fixture.device.permit()
                do {
                    _ = try await action.send(using: client, scope: scope)
                    XCTFail("Expected post-presence refusal for \(field)")
                } catch WatchIssue.changed {}
                XCTAssertEqual(launches.values.count, earlierStarts)
                XCTAssertEqual(fixture.requests("/v1/commands/t3_thread_start").count, earlierStarts)

                let fresh = try await AgentTicket.read(id, using: client)
                let new = T3Ticket(id: id, ticket: fresh)
                XCTAssertNotEqual(new.binding?.digest, shown.binding?.digest)
                let newAction = try new.action(using: client)
                fixture.device.permit()
                let result = try await newAction.send(using: client, scope: scope)
                guard case .committed = result else { return XCTFail("New preview did not commit") }
                XCTAssertEqual(launches.values.count, earlierStarts + 1)
            }
        }
    }

    private static func routeChangedBinding(
        _ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService,
        current: Record<[String: String]>, launches: Record<String>
    ) -> Bool {
        guard let binding = current.values.last else { return false }
        switch request.path {
        case "/v1/projects/p/tickets/t":
            OwnerFixture.respond(reply, data: ticketRecord(t3: t3Facet(binding)))
        case "/v1/commands/t3_thread_start":
            let id = request.headers["checklist-command-id"] ?? ""
            guard service.verifiesCommand(request, projectIDInBody: true),
                  request.fields["binding_digest"] as? String == (try? T3Binding.digest(of: binding)) else {
                reply.json(409, OwnerFixture.receipt(id, data: [:], code: "T3_BINDING_CHANGED")); return true
            }
            launches.add(id)
            reply.json(OwnerFixture.receipt(id, data: [
                "state": "started", "machine_id": binding["machine_id"]!,
                "t3_project_id": binding["t3_project_id"]!, "environment_id": binding["environment_id"]!,
                "thread_id": "host-returned",
            ]))
        default: return false
        }
        return true
    }
}

private func t3Binding() -> [String: String] {
    ["environment_id": "env", "machine_id": "host", "model": "model-1", "provider": "codex",
     "provider_instance_id": "instance", "t3_project_id": "t3-project", "workspace_identity": "volume:/p"]
}

private func t3Facet(_ binding: [String: String] = t3Binding(), link: [String: String]? = nil) -> [String: Any] {
    var row: [String: Any] = [
        "approved_origin": "https://t3.fixture.invalid",
        "start_preview": ["binding": binding, "binding_digest": try! T3Binding.digest(of: binding)],
    ]
    row["verified_thread"] = link
    return row
}
