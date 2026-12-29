import ChecklistTestFixtures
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

    func testTrashRetirementFilterUsesCanonicalSortedKeys() async throws {
        let fixture = try ProjectSettingsFixture()
        let scenario = RetirementScenario(fixture: fixture)
        fixture.configure(scenario.reply)
        let unsorted = #"{"view":{"surface":"trash","status_filter":"all","tag_filter":"all","group_by":"none","order_by":"manual"}}"#
        let unsortedFilter = Data(unsorted.utf8).base64EncodedString()
            .replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
        try await fixture.run { channel in
            let statuses = try await channel.read("taxonomy", project: ProjectSettingsFixture.project)
            let catalog = try ProjectTaxonomySnapshot(statuses, project: ProjectSettingsFixture.project)
            let status = try XCTUnwrap(catalog.rows(.status).first { $0.recordID == "review-status" })
            let preview = try await StatusRetirement.load(status, over: channel)
            XCTAssertTrue(preview.tickets.contains { $0.key == "RW-4" })
            let trashQueries = RetirementScenario.trashQueries(in: fixture.server.requests)
            XCTAssertEqual(trashQueries.count, 1)
            let query = try XCTUnwrap(trashQueries.first)
            XCTAssertNil(query["view"])
            let filter = try XCTUnwrap(query["filter"])
            XCTAssertEqual(filter, RetirementScenario.expectedTrashFilter)
            let decoded = try XCTUnwrap(RetirementScenario.decodeBase64URL(filter))
            XCTAssertEqual(String(decoding: decoded, as: UTF8.self), RetirementScenario.expectedTrashJSON)
            do {
                _ = try await channel.read("tickets", project: ProjectSettingsFixture.project, arguments: [
                    .init(name: "status_ids", value: #"["review-status"]"#),
                    .init(name: "filter", value: unsortedFilter),
                ])
                XCTFail("Expected HTTP 400 INVALID_INPUT for unsorted Trash filter keys")
            } catch {
                XCTAssertEqual(error as? ClientError, .refused(status: 400, code: "INVALID_INPUT"))
            }
        }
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
    static let expectedTrashJSON =
        #"{"view":{"group_by":"none","order_by":"manual","status_filter":"all","surface":"trash","tag_filter":"all"}}"#
    static let expectedTrashFilter =
        "eyJ2aWV3Ijp7Imdyb3VwX2J5Ijoibm9uZSIsIm9yZGVyX2J5IjoibWFudWFsIiwic3RhdHVzX2ZpbHRlciI6ImFsbCIsInN1cmZhY2UiOiJ0cmFzaCIsInRhZ19maWx0ZXIiOiJhbGwifX0"
    private static let base64URLBytes = Set("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_".utf8)
    let fixture: ProjectSettingsFixture

    static func decodeBase64URL(_ token: String) -> Data? {
        guard !token.isEmpty, token.count % 4 != 1, token.utf8.allSatisfy(base64URLBytes.contains) else { return nil }
        let standard = token.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        return Data(base64Encoded: standard + String(repeating: "=", count: (4 - standard.count % 4) % 4))
    }

    static func isCanonicalTrashFilter(_ token: String) -> Bool {
        guard let data = decodeBase64URL(token),
              let object = try? JSONSerialization.jsonObject(with: data) as? [String: [String: String]],
              let canonical = try? JSONSerialization.data(
                  withJSONObject: object, options: [.sortedKeys, .withoutEscapingSlashes]
              ) else { return false }
        let expected = ["group_by": "none", "order_by": "manual", "status_filter": "all", "surface": "trash", "tag_filter": "all"]
        return canonical == data && object == ["view": expected]
    }

    static func trashQueries(in requests: [LoopbackHTTPS.Request]) -> [[String: String]] {
        let ticketPath = "/v1/projects/\(ProjectSettingsFixture.project)/tickets"
        return requests.filter { $0.path == ticketPath }.compactMap { request in
            let items = URLComponents(string: "https://localhost/?" + (request.query ?? ""))?.queryItems ?? []
            let map = Dictionary(uniqueKeysWithValues: items.map { ($0.name, $0.value ?? "") })
            return map["filter"] != nil || map["view"] != nil ? map : nil
        }
    }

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
        guard isValidTicketQuery(values) else {
            reply.json(400, ["error": ["code": "INVALID_INPUT"]], headers: ProjectSettingsFixture.noStore)
            return true
        }
        let isTrash = values["filter"] != nil
        let index = ticketIndex(for: values, isTrash: isTrash)
        let page: [String: Any] = ["tasks": [ticket(index)], "has_more": index == 1,
                                   "next_cursor": index == 1 ? "second" as Any : NSNull()]
        let result = isTrash ? ["tickets_page": page] : page
        reply.json(["data": result], headers: ProjectSettingsFixture.noStore)
        return true
    }

    private func isValidTicketQuery(_ values: [String: String]) -> Bool {
        guard values["status_ids"] == #"["review-status"]"#, values["view"] == nil else { return false }
        return values["filter"].map(Self.isCanonicalTrashFilter) ?? true
    }

    private func ticketIndex(for values: [String: String], isTrash: Bool) -> Int {
        if values["cursor"] == "second" { return 2 }
        if values["archived"] == "true" { return 3 }
        return isTrash ? 4 : 1
    }

    private func status(_ id: String, category: String) -> [String: Any] {
        ["id": id, "project_id": ProjectSettingsFixture.project, "name": id, "category": category, "revision": 4]
    }

    private func ticket(_ index: Int) -> [String: Any] {
        ["id": "ticket-\(index)", "project_id": ProjectSettingsFixture.project, "key": "RW-\(index)",
         "title": "Synthetic ticket \(index)", "status_id": "review-status", "revision": index + 1]
    }
}
