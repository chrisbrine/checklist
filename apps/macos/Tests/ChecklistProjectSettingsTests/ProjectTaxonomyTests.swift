import ChecklistOwner
import Foundation
import XCTest
@testable import ChecklistProjectSettings
@testable import ChecklistTransport

final class ProjectTaxonomyTests: XCTestCase {
    func testRetirementUsesPagedSummariesAndRequiresSameCategory() async throws {
        let fixture = try ProjectSettingsFixture()
        let scenario = RetirementScenario(fixture: fixture)
        fixture.configure(scenario.reply)
        try await fixture.run { channel in
            let statuses = try await channel.read("taxonomy", project: ProjectSettingsFixture.project)
            let catalog = try ProjectTaxonomySnapshot(statuses, project: ProjectSettingsFixture.project)
            let status = try XCTUnwrap(catalog.rows(.status).first { $0.recordID == "review-status" })
            let target = try XCTUnwrap(catalog.rows(.status).first { $0.recordID == "second-review" })
            let wrong = try XCTUnwrap(catalog.rows(.status).first { $0.recordID == "parked-status" })
            let preview = try await StatusRetirement.load(status, over: channel)
            XCTAssertEqual(Set(preview.tickets.map(\.key)), ["RW-1", "RW-2", "RW-3", "RW-4"])
            XCTAssertThrowsError(try preview.command(target: wrong, over: channel))
            XCTAssertThrowsError(try preview.command(target: nil, over: channel))
            fixture.device.permit()
            _ = try await channel.send(preview.command(target: target, over: channel))
        }
        let commands = fixture.posts("/v1/commands/status_retire")
        XCTAssertEqual(commands.count, 1)
        let fields = try XCTUnwrap(commands.first?.fields)
        XCTAssertEqual(fields["expected_revision"] as? Int, 4)
        XCTAssertEqual(fields["remap_target_status_id"] as? String, "second-review")
        XCTAssertEqual(fields["expected_task_revisions"] as? [String: Int],
                       ["ticket-1": 2, "ticket-2": 3, "ticket-3": 4, "ticket-4": 5])
        XCTAssertFalse(fixture.server.requests.contains { $0.path.contains("/tickets/") })
    }

    func testDefaultsAndPinEditsPreserveUneditedFields() throws {
        let project = try ProjectSettingsFixture.wire(ProjectSettingsFixture.row())
        let defaults = ProjectDefaultsDraft(project)
        var edit = defaults
        edit.setEnabled("work", false)
        XCTAssertEqual(defaults, edit)
        edit.defaultKind = "bug"
        edit.setEnabled("bug", false)
        XCTAssertEqual(edit.defaultKind, "work")
        XCTAssertEqual(Set(edit.edits(from: defaults).keys), ["capture_defaults"])
        edit.grace = 33
        XCTAssertEqual(Set(edit.edits(from: defaults).keys), ["capture_defaults", "work_health_settings"])
        let prior = try ProjectSettingsFixture.wire([
            "id": "decision-1", "body": "Existing decision", "tag_ids": ["release"], "task_kinds": ["work"],
            "origin": "agent", "approved_by": "fixture-agent", "revision": 2
        ])
        var pin = ProjectDecisionDraft(prior)
        pin.kinds.insert("bug")
        XCTAssertEqual(pin.wire["task_kinds"].array, [.string("work"), .string("bug")])
        XCTAssertEqual(pin.wire["tag_ids"].array, [.string("release")])
        XCTAssertEqual(pin.wire["id"].string, "decision-1")
        XCTAssertNil(pin.wire["approved_by"].string)
    }
}

struct RetirementScenario {
    let fixture: ProjectSettingsFixture

    func reply(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        let projectPath = "/v1/projects/" + ProjectSettingsFixture.project
        switch request.path {
        case projectPath + "/taxonomy":
            let statuses = [status("review-status", category: "review"), status("second-review", category: "review"),
                            status("parked-status", category: "parked")]
            let tag: [String: Any] = ["id": "release-tag", "project_id": ProjectSettingsFixture.project,
                                      "name": "Release", "color": "purple", "revision": 2]
            reply.json(["data": ["statuses": statuses, "tags": [tag], "revision": 4]], headers: ProjectSettingsFixture.noStore)
            return true
        case projectPath + "/tickets":
            let args = URLComponents(string: "https://localhost/?" + (request.query ?? ""))?.queryItems ?? []
            return tickets(args, reply)
        case "/v1/commands/status_retire":
            return fixture.command(request, reply, data: status("review-status", category: "review"))
        default: return false
        }
    }

    private func tickets(_ args: [URLQueryItem], _ reply: LoopbackHTTPS.Reply) -> Bool {
        let values = Dictionary(uniqueKeysWithValues: args.map { ($0.name, $0.value ?? "") })
        guard values["status_ids"] == #"["review-status"]"# else {
            reply.json(400, ["error": ["code": "INVALID_INPUT"]])
            return true
        }
        let index = if values["cursor"] == "second" { 2 } else if values["archived"] == "true" { 3 }
            else if values["view"] != nil { 4 } else { 1 }
        let page: [String: Any] = ["tasks": [ticket(index)], "has_more": index == 1,
                                   "next_cursor": index == 1 ? "second" as Any : NSNull()]
        let result = values["view"] == nil ? page : ["tickets_page": page]
        reply.json(["data": result], headers: ProjectSettingsFixture.noStore)
        return true
    }

    private func status(_ id: String, category: String) -> [String: Any] {
        ["id": id, "project_id": ProjectSettingsFixture.project, "name": id, "category": category, "revision": 4]
    }

    private func ticket(_ index: Int) -> [String: Any] {
        ["id": "ticket-\(index)", "project_id": ProjectSettingsFixture.project, "key": "RW-\(index)",
         "title": "Synthetic ticket \(index)", "status_id": "review-status", "revision": index + 1]
    }
}
