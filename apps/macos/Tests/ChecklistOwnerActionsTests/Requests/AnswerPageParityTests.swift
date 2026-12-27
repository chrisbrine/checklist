import SwiftUI
import XCTest
@testable import ChecklistNeedsYou
@testable import ChecklistNeedsYouPlace
@testable import ChecklistOwner
@testable import ChecklistSharedNeedsYou
@testable import ChecklistTestFixtures
@testable import ChecklistTransport

/// The Mac page inputs through the signed POST. Rendering and the physical press are tested separately.
@MainActor
final class AnswerPageParityTests: XCTestCase {
    private struct Example: Sendable {
        let id, name, method: String
        let item: WatchValue

        // Keep an optional second field so the page can edit the form. Short forms belong to the strip.
        var row: [String: Any] {
            var row = requestRow(withReview: false)
            let kind = item["detail"]["fields"].array.first?["kind"].string
            var question: [String: Any] = ["id": "q", "type": kind == "file" ? "text" : kind ?? "text",
                                            "prompt": "Where?", "required": kind != "file"]
            if kind == "choice" { question["options"] = [["id": "a", "label": "North"], ["id": "b", "label": "South"]] }
            row["id"] = id
            row["questions"] = [question]
            row["file_requests"] = [["id": "f", "kind": "file", "prompt": "Drawing",
                                     "required": kind == "file", "optional_explanation": true]]
            return row
        }

        var expected: WatchValue {
            var fields = item["arguments"].fields
            fields["project_id"] = .string("p")
            fields["request_id"] = .string(id)
            fields["expected_revision"] = .integer(11)
            fields["form_revision"] = .integer(7)
            fields["form_identity"] = .string("form-7")
            return .object(fields)
        }

        var receipt: [String: Any] {
            switch item["action"].string {
            case "answer": ["id": id, "state": "answered"]
            case "cancel": ["id": id, "state": "canceled"]
            default: ["id": id, "state": "pending", "owner_snoozed": name == "snooze"]
            }
        }
    }

    func testEachPageSendsOneVerifiedCommandWithTheSameExactArguments() async throws {
        let url = URL(fileURLWithPath: #filePath).deletingLastPathComponent().appending(path: "../../Shared/request-cases.json")
        let cases = try JSONDecoder().decode(WatchValue.self, from: Data(contentsOf: url))["cases"].array
        let names = ["text", "one choice", "approved", "passed", "file", "clarification", "cannot_do", "snooze", "cancel"]
        let examples = try names.enumerated().map { index, name in
            let item = try XCTUnwrap(cases.first { $0["name"].string == name }, name)
            return try Example(id: "request-\(index)", name: name, method: item.requiredText("method"), item: item)
        }
        let native = try await posts(examples, shared: false)
        let shared = try await posts(examples, shared: true)
        XCTAssertEqual(shared, native)
    }

    private func server(_ examples: [Example]) throws -> OwnerFixture {
        try OwnerFixture { request, reply, service in
            if request.method == "GET", let example = examples.first(where: { request.path == "/v1/projects/p/requests/" + $0.id }) {
                OwnerFixture.respond(reply, data: ["request": example.row])
            } else if request.method == "POST", request.path.hasPrefix("/v1/commands/"),
                      let id = request.fields["request_id"] as? String, let example = examples.first(where: { $0.id == id }),
                      request.path == "/v1/commands/" + example.method {
                OwnerFixture.accept(request, using: service, reply, data: example.receipt)
            } else { return false }
            return true
        }
    }

    private func posts(_ examples: [Example], shared: Bool) async throws -> [Data] {
        let fixture = try server(examples)
        try await fixture.withSession { scope in
            let name = "org.checklist.test.\(UUID())"
            let defaults = try XCTUnwrap(UserDefaults(suiteName: name))
            defer { defaults.removePersistentDomain(forName: name) }
            let visit = NeedsYouVisit(window: nil, defaults: defaults)
            let links = NeedsYouBridge.Links(ticket: { _ in }, project: { _ in }, sheet: { _ in })
            let bridge = shared ? NeedsYouBridge(fixture.client, visit: visit, links: links) : nil
            let before = fixture.device.signaturesProduced
            for example in examples {
                let session = try await open(example, fixture.client, scope, bridge)
                let plan = try await prepare(example, session, bridge)
                fixture.device.permit()
                let desk = session.desk
                let outcome = try await desk.send(plan, permit: desk.reserve(plan))
                XCTAssertNotNil(outcome, example.name)
            }
            XCTAssertEqual(fixture.device.signaturesProduced - before, examples.count)
        }
        let sent = fixture.server.requests.filter { $0.method == "POST" && $0.path.hasPrefix("/v1/commands/") }
        XCTAssertEqual(sent.map(\.path), examples.map { "/v1/commands/" + $0.method })
        XCTAssertEqual(fixture.requests("/v1/command-admissions").count, examples.count)
        let challenges = fixture.requests("/v1/auth/owner/challenges")
        XCTAssertEqual(try challenges.map { try XCTUnwrap($0.fields["method"] as? String) }, examples.map(\.method))
        for (post, example) in zip(sent, examples) {
            XCTAssertEqual(try JSONDecoder().decode(WatchValue.self, from: post.body), example.expected, example.name)
        }
        return sent.map(\.body)
    }

    private func open(_ example: Example, _ client: ChecklistClient, _ scope: InstallationScope,
                      _ bridge: NeedsYouBridge?) async throws -> AnswerSession {
        if let bridge {
            let request = RequestTarget(project: "p".opaqueID, request: example.id.opaqueID).shared
            bridge.keep([request.project])
            try await bridge.select(request, at: .init(revision: "11", form: "7"))
            return try XCTUnwrap(bridge.session, example.name)
        }
        let entry = try InboxEntry(wire(fixtureEntry("request", example.id)))
        let desk = RequestDesk.of(client, RequestTarget(entry))
        let form = try await OwnerRequest.read(client, entry: entry)
        try await desk.install(form, for: scope)
        return AnswerSession(desk: desk)
    }

    private func prepare(_ example: Example, _ session: AnswerSession, _ bridge: NeedsYouBridge?) async throws -> AnswerPlan {
        let desk = session.desk, draft = example.item["draft"]
        let form = try XCTUnwrap(desk.request)
        if let file = draft["files"]["f"].array.first { try await chooseFile(file, desk, bridge) }
        fill(draft, on: desk, bridge: bridge)
        switch example.name {
        case "snooze": return try XCTUnwrap(session.plan(.snooze))
        case "clarification": session.mode = .ask
        case "cannot_do": session.mode = .cannot
        case "cancel": session.mode = .cancel
        default: break
        }
        if let reason = draft["explanation"].string, !reason.isEmpty { session.binding(RequestDraft.note).wrappedValue = reason }
        return try XCTUnwrap(AnswerScene(session, form).plan, example.name)
    }

    private func fill(_ draft: WatchValue, on desk: RequestDesk, bridge: NeedsYouBridge?) {
        let text = draft["text"]["q"].string, choice = draft["selections"]["q"].array.first?.string
        let note = draft["file_notes"]["f"].string
        if let bridge {
            let source = NeedsYouSource(view: UUID(), sequence: 1)
            if let text { XCTAssertNotNil(bridge.edit("q", .text(text), from: source, seen: 0)) }
            if let choice { XCTAssertNotNil(bridge.edit("q", .options([choice]), from: source, seen: 0)) }
            if let note { XCTAssertNotNil(bridge.edit("f", .text(note), from: source, seen: 0)) }
        } else {
            let source = NativeDraftSource()
            let current = source.displayed(desk.draft, form: desk.request)
            var edited = current
            if let text { edited.updateChoiceText(text, for: "q".opaqueID, custom: false, multiple: false) }
            if let choice { edited.chooseOption(choice.opaqueID, for: "q".opaqueID, multiple: false, selected: false) }
            edited.fileNotes["f".opaqueID] = note
            source.update(edited, from: current, on: desk)
        }
    }

    // Start with an uploaded copy beside the draft. Each page must explicitly take it into the answer.
    private func chooseFile(_ value: WatchValue, _ desk: RequestDesk, _ bridge: NeedsYouBridge?) async throws {
        let file = try AnswerFile(objectID: value.requiredText("object_id"), objectVersion: value.requiredRevision("object_version"),
                                  sha256: value.requiredText("sha256"), name: value.requiredText("name"), size: Int64(value.requiredText("size")))
        let field = "f".opaqueID
        let note = try desk.note(field, NativeDraftSource().next(), 0)
        let question = try XCTUnwrap(desk.request?.fileQuestions.first)
        let place = try await desk.record(.uploaded(file), note, question, beside: true)
        XCTAssertEqual(place, .beside)
        if let bridge {
            let seen = try XCTUnwrap(desk.projection.fields[field]?.filesSeen)
            try bridge.file(.choose(0), field: "f", from: .init(view: UUID(), sequence: 1), seen: seen)
        } else {
            desk.resolveFile(0, field: field, use: true, version: desk.version)
        }
    }
}
