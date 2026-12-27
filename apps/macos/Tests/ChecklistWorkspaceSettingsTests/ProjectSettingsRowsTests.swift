@testable import ChecklistTestFixtures
import ChecklistOwner
@testable import ChecklistProjectSettings
@testable import ChecklistTransport
import Foundation
import XCTest

final class ProjectSettingsRowsTests: XCTestCase {
    private static let projectID = "2121ffdc-c7d8-4b7c-bd06-dc05a6e966dd"
    private static let png1x1 = Data(base64Encoded:
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNQcEgAAAFEAMELjZZCAAAAAElFTkSuQmCC")!

    private func ordinary(_ fields: [String: WatchValue]) -> Bool {
        fields["agent_rule_changes"] == nil && fields["policy"]?.fields["agent_rule_changes"] == nil
    }

    func testRows162To168IdentityIconValidationAndExactAssetKey() async throws {
        let base = try wire(Self.projectRow())
        let basis = try ProjectRevision(base, project: Self.projectID)
        var identity = ProjectIdentity(base)
        identity.name = "Renamed Studio"; identity.prefix = "rs"; identity.symbol = "sparkles"; identity.accent = "blue"
        let edits = identity.edits(from: ProjectIdentity(base))
        XCTAssertEqual(Set(edits.keys), ["name", "key_prefix", "icon", "accent"])
        XCTAssertTrue(ordinary(edits))
        XCTAssertFalse(ordinary(["policy": .object(["agent_rule_changes": .string("allowed")])]))
        XCTAssertNoThrow(try ProjectIconFile.validate(Self.png1x1))
        XCTAssertThrowsError(try ProjectIconFile.validate(Data("plain text".utf8)))
        XCTAssertThrowsError(try ProjectIconFile.validate(Data(repeating: 0, count: ProjectIconFile.maximumBytes + 1)))
        let clear = ProjectCommand.bound("project_icon_clear", basis)
        XCTAssertEqual(clear.fields, ["expected_revision": .integer(7)])
        XCTAssertTrue(ordinary(clear.fields))

        let fixture = try OwnerFixture { _, _, _ in false }
        try await fixture.withSession { scope in
            let reader = ProjectIconReader(client: fixture.client, scope: scope, project: Self.projectID, generation: "2")
            var record = Self.projectRow()
            record["icon_asset"] = ["object_id": "01234567-89ab-4cde-8f01-234512345678",
                                    "object_version": 3, "sha256": fixtureDigest, "availability": "available"]
            XCTAssertNotNil(IconReadKey(project: try wire(record), reader: reader))
            record["id"] = "other-project"
            XCTAssertNil(IconReadKey(project: try wire(record), reader: reader))
        }
    }

    func testRows169To171WorkspaceGuidanceAndArchiveRevisionGuard() throws {
        let origin = try ServerOrigin("https://checklist.example")
        let base = try wire(Self.projectRow())
        let basis = try ProjectRevision(base, project: Self.projectID)
        let create = try ProjectSetupGuidance.createInstruction(identity: ProjectIdentity(base), origin: origin)
        XCTAssertTrue(create.contains("Omit `command_id`") && create.contains("binds no folder"))
        let bind = try ProjectSetupGuidance.workspaceBindInstruction(projectID: Self.projectID, origin: origin)
        XCTAssertTrue(bind.contains("project_workspace_bind") && bind.contains("never repeat `project_create`"))
        XCTAssertThrowsError(try ProjectSetupGuidance.workspaceBindInstruction(projectID: "../escape", origin: origin))
        let archive = ProjectCommand.archive(basis, archived: true)
        let restore = ProjectCommand.archive(basis, archived: false)
        XCTAssertEqual(archive.fields, ["archived": .boolean(true), "expected_revision": .integer(7)])
        XCTAssertEqual(restore.fields, ["archived": .boolean(false), "expected_revision": .integer(7)])
        XCTAssertTrue(ordinary(archive.fields))
    }

    func testRows172To180ContextDefaultsWorkflowAndObsoletePreview() throws {
        let base = try wire(Self.projectRow())
        let basis = try ProjectRevision(base, project: Self.projectID)
        var context = ProjectContextDraft(base); context.brief = "Updated release brief"
        context.decisions.append(ProjectDecisionDraft(try wire(["body": "Pin playtest checks", "task_kinds": ["playtest"]])))
        let contextCmd = try XCTUnwrap(context.command(from: ProjectContextDraft(base), basis: basis))
        XCTAssertEqual(Set(contextCmd.fields.keys), ["brief", "pinned_decisions", "expected_revision"])
        XCTAssertTrue(ordinary(contextCmd.fields))

        var defaults = ProjectDefaultsDraft(base)
        defaults.setEnabled("asset", false)
        defaults.hints[0].brief = "Attach a reproduction"
        defaults.group = "none"
        defaults.alerts = "quiet"
        defaults.inactivity = 35
        let defaultEdits = defaults.edits(from: ProjectDefaultsDraft(base))
        XCTAssertEqual(Set(defaultEdits.keys), ["capture_defaults", "default_view", "alert_override", "work_health_settings"])
        XCTAssertTrue(ordinary(defaultEdits))

        var workflow = ProjectWorkflowDraft(base["policy"])
        workflow.setPreset("codex_led"); workflow.setRole("reviewer", choice: "gemini", kind: "bug")
        workflow.policy["required_gates"] = .array([.string("review"), .string("owner")])
        workflow.policy["allow_human_decision_evidence"] = .boolean(true)
        workflow.policy["review_batch_policy"] = .string("complete_passing_independently")
        workflow.policy["review_requirements"] = try wire(["default": ["checks": [["id": "qa", "text": "Verify"]]]])
        XCTAssertEqual(workflow.roleChoice("reviewer", kind: "bug"), "gemini")
        XCTAssertEqual(workflow.wire["agent_rule_changes"], base["policy"]["agent_rule_changes"])

        let change = ProjectPolicyChange(policy: workflow.wire, mode: "checkpoint_active")
        XCTAssertEqual(change.propose(basis).fields["policy"], workflow.wire)
        let proposalData = try wire([
            "id": "01234567-89ab-4cde-8f01-23456789abcd", "digest": fixtureDigest, "revision": 1,
            "project_revision": 7, "project_id": Self.projectID, "mode": "checkpoint_active",
        ])
        let preview = try ProjectPolicyPreview(proposalData, draft: change, basis: basis)
        XCTAssertThrowsError(try preview.apply(basis, reason: "Apply", current: .init(policy: workflow.wire, mode: "future_attempts")))
        let apply = try preview.apply(basis, reason: "Apply", current: change)
        XCTAssertEqual(apply.method, "policy_apply"); XCTAssertTrue(ordinary(apply.fields))
    }

    func testRows181To184TaxonomyAndStatusRetirementRejectsStalePreview() async throws {
        let ticketRev = Record<Int>()
        let fixture = try Self.taxonomyFixture(ticketRev: ticketRev)
        try await fixture.withSession { scope in
            let before = fixture.device.signaturesProduced
            let channel = ProjectSettingsClient(client: fixture.client, scope: scope, isCurrent: { true })
            let taxonomy = try await channel.read("taxonomy", project: Self.projectID)
            let snapshot = try ProjectTaxonomySnapshot(taxonomy, project: Self.projectID)
            let oldStatus = try XCTUnwrap(snapshot.rows(.status).first { $0.recordID == "st-old" })
            let sameCat = try XCTUnwrap(snapshot.rows(.status).first { $0.recordID == "st-new" })
            let wrongCat = try XCTUnwrap(snapshot.rows(.status).first { $0.recordID == "st-park" })
            let tag = try XCTUnwrap(snapshot.rows(.tag).first)
            XCTAssertEqual(tag.name, "Release")
            let edits: [String: WatchValue] = ["name": .string("QA"), "color": .string("blue"), "sort_order": .integer(2)]
            let rename = try tag.command("edit", fields: edits, over: channel)
            XCTAssertEqual(rename.fields["expected_revision"], .integer(2))
            XCTAssertEqual(try tag.command("retire", over: channel).fields["tag_id"], .string("tag-rel"))
            XCTAssertEqual(try oldStatus.command("edit", fields: edits, over: channel).fields["expected_revision"], .integer(4))
            let preview = try await StatusRetirement.load(oldStatus, over: channel)
            XCTAssertThrowsError(try preview.command(target: nil, over: channel))
            XCTAssertThrowsError(try preview.command(target: wrongCat, over: channel))
            let retire = try preview.command(target: sameCat, over: channel)
            XCTAssertEqual(retire.fields["remap_target_status_id"], .string("st-new"))
            XCTAssertEqual(retire.fields["expected_task_revisions"], .object(["task-1": .integer(3)]))
            XCTAssertTrue(ordinary(retire.fields))
            ticketRev.add(4); fixture.device.permit()
            do { _ = try await channel.send(retire); XCTFail("Stale retirement preview was accepted") }
            catch { XCTAssertEqual(error as? ClientError, .stale) }
            XCTAssertEqual(fixture.device.signaturesProduced, before)
        }
        XCTAssertTrue(fixture.requests("/v1/commands/status_retire").isEmpty)
    }

    private static func taxonomyFixture(ticketRev: Record<Int>) throws -> OwnerFixture {
        let basePath = "/v1/projects/" + projectID
        return try OwnerFixture { request, reply, _ in
            switch request.path {
            case basePath + "/taxonomy":
                OwnerFixture.respond(reply, data: [
                    "revision": 4,
                    "statuses": [
                        ["id": "st-old", "project_id": projectID, "name": "Old Review", "category": "review", "sort_order": 1, "revision": 4],
                        ["id": "st-new", "project_id": projectID, "name": "Peer Review", "category": "review", "sort_order": 2, "revision": 5],
                        ["id": "st-park", "project_id": projectID, "name": "Parked", "category": "parked", "sort_order": 3, "revision": 2],
                    ],
                    "tags": [["id": "tag-rel", "project_id": projectID, "name": "Release", "color": "purple", "sort_order": 1, "revision": 2]],
                ])
            case basePath + "/tickets":
                let isTrash = request.query?.contains("filter=") == true
                let isArchived = request.query?.contains("archived=true") == true
                let tasks: [[String: Any]] = (!isTrash && !isArchived) ? [[
                    "id": "task-1", "project_id": projectID, "key": "RW-1", "title": "Affected",
                    "status_id": "st-old", "revision": ticketRev.values.last ?? 3,
                ]] : []
                let page: [String: Any] = ["tasks": tasks, "has_more": false, "next_cursor": NSNull()]
                OwnerFixture.respond(reply, data: isTrash ? ["tickets_page": page] : page)
            default: return false
            }
            return true
        }
    }

    private static func projectRow() -> [String: Any] {
        ["id": projectID, "project_id": projectID, "name": "Release Workshop", "key_prefix": "RW",
         "icon": "hammer", "accent": "purple", "revision": 7, "brief": "Initial brief",
         "policy": ["routing_preset": "shared", "agent_rule_changes": "owner_only"]]
    }
}
