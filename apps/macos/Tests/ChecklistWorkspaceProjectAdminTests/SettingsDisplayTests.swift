import ChecklistOwner
import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation
import XCTest
@testable import ChecklistWorkspaceProjectAdmin

final class SettingsDisplayTests: XCTestCase {
    static let project: WatchValue = .object([
        "id": .string("alpine"), "revision": .integer(7), "name": .string("Alpine"), "key_prefix": .string("AL"),
        "archived": .boolean(false), "icon_asset": .object(["object_id": .string("private-object")]),
        "workspace_binding": .object(["label": .string("Builds"), "revision": .integer(2), "root_ref": .string("private-root")]),
        "policy": .object(["agent_rule_changes": .string("owner_only"), "routing_preset": .string("shared")])
    ])

    func testEveryScreenCreatesAnAuthorizedSnapshotWithoutRawRecords() throws {
        let taxonomy = WatchValue.object(["tags": .array([]), "statuses": .array([])])
        var editor = try ProjectEditor(project: Self.project, id: "alpine", taxonomy: taxonomy)
        for section in SettingsSection.allCases {
            XCTAssertTrue(try editor.navigate(section.control.name))
            let snapshot = try editor.display.snapshot()
            XCTAssertFalse(snapshot.json.contains("private-"))
            XCTAssertFalse(snapshot.json.contains("root_ref"))
            XCTAssertTrue(editor.display.controls.contains { $0.name == section.control.name })
            XCTAssertFalse(editor.display.groups.flatMap(\.fields).contains { $0.name == "agent_rule_changes" })
        }
    }

    func testOnlyDisplayedFieldsAreDraftable() throws {
        var editor = try ProjectEditor(project: Self.project, id: "alpine", taxonomy: .object(["tags": .array([]), "statuses": .array([])]))
        let values = ["name": "Ridge", "prefix": "R", "symbol": "leaf", "accent": "teal"]
        XCTAssertThrowsError(try editor.edit("edit_workflow", values: values))
        XCTAssertThrowsError(try editor.edit("edit_identity", values: values.merging(["command": "test"]) { $1 }))
        XCTAssertThrowsError(try editor.edit("edit_identity", values: values.merging(["accent": "bad"]) { $1 }))
        try editor.edit("edit_identity", values: values)
        XCTAssertEqual(editor.identity.name, "Ridge")
    }

    func testReturningToInheritanceKeepsExistingChecksAndExactPolicyShape() throws {
        let rule = WatchValue.object(["checks": .array([]), "reject_bar": .string("Keep this")])
        let sibling = WatchValue.object(["kind": .string("work"), "requirement": rule])
        let originals: [WatchValue?] = [
            nil, .object([:]), .object(["kind_overrides": .array([])]), .object(["default": rule]),
            .object(["default": rule, "kind_overrides": .array([sibling])])
        ]
        for original in originals {
            var policy = Self.project["policy"].fields
            policy["review_requirements"] = original
            var workflow = WorkflowEditor(.object(policy))
            workflow.kind = "bug"
            XCTAssertTrue(try workflow.navigate("customize_checks"))
            XCTAssertTrue(try workflow.navigate("reset_checks"))
            XCTAssertEqual(workflow.draft.policy, policy)
        }
    }

    func testRefreshDoesNotReplaceAnotherWindowsStatusDraftWithTagControls() throws {
        let taxonomy = WatchValue.object(["tags": .array([]), "statuses": .array([])])
        var tags = try ProjectEditor(project: Self.project, id: "alpine", taxonomy: taxonomy)
        XCTAssertTrue(try tags.navigate("show_tags"))
        var statuses = try ProjectEditor(project: Self.project, id: "alpine", taxonomy: taxonomy)
        XCTAssertTrue(try statuses.navigate("show_statuses"))
        XCTAssertTrue(try statuses.navigate("add_status"))
        try statuses.edit("edit_status", values: ["name": "Keep me", "color": "teal", "order": "0", "category": "queued"])
        let saved = try SettingsDraft(statuses)
        var current = try ProjectEditor(project: Self.project, id: "alpine", taxonomy: taxonomy)
        try saved.restore(into: &current)
        current.resumeNavigation(from: tags)
        XCTAssertEqual(current.section, .tags)
        XCTAssertTrue(current.display.groups.contains { $0.title.contains("Save or cancel") })
        XCTAssertTrue(current.display.groups.allSatisfy { $0.draft == nil && $0.actions.isEmpty })
        XCTAssertTrue(try current.navigate("show_statuses"))
        XCTAssertEqual(try SettingsDraft(current).taxon?.name, "Keep me")
    }

    func testLongRejectionRuleSurvivesEvidenceToggle() throws {
        let existing = String(repeating: "界", count: 667)
        var project = Self.project.fields
        var policy = Self.project["policy"].fields
        policy["review_requirements"] = .object(["default": .object([
            "reject_bar": .string(existing), "required_evidence_types": .array([]), "checks": .array([])
        ])])
        project["policy"] = .object(policy)
        var editor = try ProjectEditor(project: .object(project), id: "alpine", taxonomy: .object(["tags": .array([]), "statuses": .array([])]))
        XCTAssertTrue(try editor.navigate("show_workflow"))
        var fields = try inputs(editor, "edit_review", limits: ["reject": 4_000])
        XCTAssertEqual(fields["reject"]?.utf8.count, 2_001)
        fields["image"] = "true"
        try editor.edit("edit_review", values: fields)
        let rule = editor.policy.change.policy["review_requirements"]["default"]
        XCTAssertEqual(rule["reject_bar"], .string(existing))
        XCTAssertEqual(rule["required_evidence_types"], .array([.string("image")]))
    }

    func testOfferedByteLimitsMatchValidationForStartersStatusesAndTags() throws {
        var editor = try ProjectEditor(project: Self.project, id: "alpine", taxonomy: .object(["tags": .array([]), "statuses": .array([])]))
        XCTAssertTrue(try editor.navigate("show_defaults"))
        _ = try inputs(editor, "starter_bug", limits: ["brief": 400, "outcome": 400])
        for kind in ["status", "tag"] {
            XCTAssertTrue(try editor.navigate(kind == "status" ? "show_statuses" : "show_tags"))
            XCTAssertTrue(try editor.navigate("add_" + kind))
            _ = try inputs(editor, "edit_" + kind, limits: ["name": 100])
        }
    }

    private func inputs(_ editor: ProjectEditor, _ name: String, limits: [String: Int]) throws -> [String: String] {
        let view = editor.display
        let json = try view.snapshot().json
        let offered = try JSONDecoder().decode(WatchValue.self, from: Data(json.utf8))["drafts"][name]
        let group = try XCTUnwrap(view.groups.first { $0.draft == name })
        let values = Dictionary(uniqueKeysWithValues: group.fields.map { ($0.name, $0.value) })
        for (key, bytes) in limits {
            XCTAssertEqual(offered[key].integer, Int64(bytes))
            var trial = values
            trial[key] = String(repeating: "é", count: bytes / 2)
            try view.validate(name, values: trial)
            trial[key, default: ""] += "a"
            XCTAssertThrowsError(try view.validate(name, values: trial))
        }
        return values
    }

    func testCarryForwardRequiresTheSameUnsubmittedValues() throws {
        let taxonomy = WatchValue.object(["tags": .array([]), "statuses": .array([])])
        var editor = try ProjectEditor(project: Self.project, id: "alpine", taxonomy: taxonomy)
        editor.context.brief = "Keep this"
        editor.identity.name = "Ridge"
        var latest = Self.project.fields
        latest["revision"] = .integer(8)
        latest["name"] = .string("Ridge")
        for changed in [false, true] {
            if changed { latest["brief"] = .string("Someone else's edit") }
            var draft = try SettingsDraft(editor)
            let record = WatchValue.object(latest)
            let remaining = try draft.remaining(after: "save_identity", project: record)
            XCTAssertNotNil(remaining)
            XCTAssertNil(draft.fields["name"])
            var next = try ProjectEditor(project: record, id: "alpine", taxonomy: taxonomy)
            if changed { XCTAssertThrowsError(try draft.restore(into: &next)) }
            else {
                try draft.restore(into: &next)
                XCTAssertEqual(next.context.brief, "Keep this")
            }
        }
    }
}
