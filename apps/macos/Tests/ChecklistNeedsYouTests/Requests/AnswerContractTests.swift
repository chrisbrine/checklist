import XCTest
@testable import ChecklistFileReferences
@testable import ChecklistNeedsYou
@testable import ChecklistOwner
@testable import ChecklistTestFixtures
@testable import ChecklistTransport

@MainActor
final class AnswerContractTests: XCTestCase {
    func testEverySharedExampleHasExactNativeArgumentsAndLines() throws {
        let url = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().appending(path: "Shared/request-cases.json")
        let examples = try JSONDecoder().decode(WatchValue.self, from: Data(contentsOf: url))["cases"].array
        XCTAssertGreaterThanOrEqual(examples.count, 23)
        let fixture = try OwnerFixture { _, _, _ in false }
        defer { fixture.server.close() }
        for example in examples {
            let name = try example.requiredText("name")
            let form = try request(example["detail"])
            let response = try XCTUnwrap(RequestResponse(rawValue: try example.requiredText("action")))
            let answer = try draft(example["draft"])
            let seen = example["draft"]["inspected"].array
            let targets = form.evidence.filter { seen.contains(.string($0.attachment)) }
            let action = try? form.action(response, draft: answer, inspected: Set(targets), client: fixture.client)
            XCTAssertEqual(form.short == nil ? "long" : "short", example["expected"]["form"].string, name)
            guard example["arguments"] != .null else { XCTAssertNil(action, name); continue }
            let plan = try AnswerPlan(version: UUID(), response: response, action: XCTUnwrap(action, name), draft: answer)
            let statement = try AnswerStatement(plan, for: form)
            XCTAssertEqual(plan.action.intent.method, example["method"].string, name)
            var body = statement.arguments.fields
            for key in form.fence.fields.keys { XCTAssertEqual(body.removeValue(forKey: key), form.fence[key], name) }
            XCTAssertEqual(body.removeValue(forKey: "project_id"), .string("p"))
            XCTAssertEqual(WatchValue.object(body), example["arguments"], name)
            XCTAssertEqual(statement.effect, expectedEffect(name), name)
            XCTAssertEqual(statement.lines, example["lines"].array.compactMap(\.string), name)
        }
    }

    private func expectedEffect(_ name: String) -> String {
        switch name {
        case "cancel": "The request is canceled."
        case "snooze": "The request is snoozed."
        case "unsnooze": "The request reopens."
        case "not_checked", "part", "cannot_do", "cannot_do filled", "clarification", "clarification filled":
            "The request stays open."
        default: "The request closes."
        }
    }

    private func request(_ detail: WatchValue) throws -> OwnerRequest {
        let fields = detail["fields"].array
        var row = detail["summary"].fields
        row["project_name"] = .string("Example")
        for key in ["revision", "form_revision"] {
            row[key] = .integer(try XCTUnwrap(Int64(try detail["summary"].requiredText(key))))
        }
        row["form_identity"] = detail["form_identity"]
        row["owner_actions"] = detail["actions"]
        let fileKinds = Set(["file", "directory", "either"])
        row["questions"] = .array(fields.filter { !fileKinds.contains($0["kind"].string ?? "") }.map(question))
        row["file_requests"] = .array(fields.filter { fileKinds.contains($0["kind"].string ?? "") }.map(question))
        row["inspection_targets"] = .array(try detail["files"].array.map { item in
            var file = item.fields
            file["object_version"] = .integer(try XCTUnwrap(Int64(try item.requiredText("version"))))
            file["attachment_revision"] = .integer(1)
            return .object(file)
        })
        return try OwnerRequest(entry: InboxEntry(.object(row)), request: .object(row), review: .null)
    }

    private func question(_ item: WatchValue) -> WatchValue {
        var fields = item.fields
        fields["prompt"] = item["label"]
        fields["type"] = item["kind"]
        fields["optional_explanation"] = item["explains_file"]
        return .object(fields)
    }

    private func draft(_ value: WatchValue) throws -> RequestDraft {
        var answer = RequestDraft()
        for (key, text) in value["text"].fields { answer.text[key.opaqueID] = text.string }
        for (key, items) in value["selections"].fields { answer.selections[key.opaqueID] = items.array.compactMap(\.string.opaqueID) }
        for (key, text) in value["file_notes"].fields { answer.fileNotes[key.opaqueID] = text.string }
        for (key, files) in value["files"].fields {
            answer.files[key.opaqueID] = try files.array.map {
                if $0["attachment_id"].string != nil {
                    let kind = LocalReferenceKind(rawValue: $0["kind"].string ?? "file") ?? .file
                    let meta = ProofFileMetadata(
                        localRef: "00000000-0000-4000-8000-000000000099", kind: kind,
                        name: try $0.requiredText("name"), size: Int64(try $0.requiredText("size")) ?? 0,
                        sha256: try $0.requiredText("sha256")
                    )
                    return AnswerFile(reference: SavedLocalReference(
                        attachmentID: try $0.requiredText("attachment_id"),
                        revision: try $0.requiredRevision("revision"), workspaceRevision: 1, file: meta
                    ))
                }
                return try AnswerFile(objectID: $0.requiredText("object_id"), objectVersion: $0.requiredRevision("object_version"),
                                      sha256: $0.requiredText("sha256"), name: $0.requiredText("name"), size: Int64($0.requiredText("size")))
            }
        }
        answer.explanation = value["explanation"].string ?? ""
        return answer
    }
}
