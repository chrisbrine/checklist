import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistTransport

final class MachineApprovalTests: XCTestCase {
    func testOnlyThePinnedIntentAndSingleScopeAreAccepted() throws {
        let value = MachineApprovalWire.form()
        let input = try MachineApprovalWire.encode(value)
        let approval = try MachineApprovalIntent(input, digest: input.sha256, epoch: "1")
        XCTAssertTrue(String(decoding: approval.approval.arguments, as: UTF8.self).contains("fixture-project"))
        XCTAssertEqual(approval.installation.origin.description, "https://checklist.example.test:8443")
        XCTAssertEqual(approval.approval.route, ["v1", "auth", "machines", "enrollments"])
        XCTAssertThrowsError(try MachineApprovalIntent(input, digest: String(repeating: "0", count: 64), epoch: "1"))
        try assertRefused(provider: ["claude", "codex"])
        try assertRefused(workspaceCount: 2)
        try assertRefused(binding: "desktop")
        try assertRefused(capabilities: ["work_claim", "work_claim"])
        try assertRefused(capabilities: ["full", "work_claim"])
        try assertRefused(capabilities: ["owner_pairing"])
        let repeatedField = Data(#"{"origin":"https://wrong.invalid","origin":"https://right.invalid"}"#.utf8)
        XCTAssertThrowsError(try MachineApprovalIntent(repeatedField, digest: repeatedField.sha256, epoch: "1"))
    }

    func testExplicitKnownCapabilitiesCanExceedSixtyFourNames() throws {
        let capabilities = Array(AgentCapabilities.catalog.sorted().prefix(65))
        XCTAssertEqual(capabilities.count, 65)
        let input = try MachineApprovalWire.encode(MachineApprovalWire.form(capabilities: capabilities))
        let intent = try MachineApprovalIntent(input, digest: input.sha256, epoch: "1")
        let body = try JSONDecoder().decode(WatchValue.self, from: intent.approval.arguments)
        XCTAssertEqual(body["machine"]["workspaces"].array.first?["capabilities"].array.compactMap(\.string), capabilities)
    }

    func testWorkerProjectSetupAndSubmissionGrants() throws {
        let names = ["changes_list", "my_work", "project_create", "work_resume", "work_submit_prepare", "work_validate"]
        let input = try MachineApprovalWire.encode(MachineApprovalWire.form(capabilities: names))
        XCTAssertNoThrow(try MachineApprovalIntent(input, digest: input.sha256, epoch: "1"))
        for brokerTool in ["project_workspace_bind", "work_source_capture", "service_info", "operation_wait",
                           "operation_get", "command_status"] {
            XCTAssertFalse(AgentCapabilities.accepts([brokerTool]))
        }
    }

    func testDisabledAssistantContactCapabilitiesAreRefused() throws {
        XCTAssertTrue(AgentCapabilities.accepts(["message_send", "session_list"]))
        for capability in ["agent_message_send", "agent_resolve"] {
            XCTAssertFalse(AgentCapabilities.catalog.contains(capability))
            XCTAssertFalse(AgentCapabilities.accepts([capability]))
            XCTAssertFalse(AgentCapabilities.accepts(["message_send", capability]))
            try assertRefused(capabilities: [capability])
            XCTAssertThrowsError(try MachineAdministration.grants(issuer: "fixture", capabilities: [capability]))
        }
    }

    func testMacApprovalAcceptsCombinedDesktopGrant() throws {
        let choices = [["claude_desktop", "codex_desktop", "claude_mac", "codex_mac", "gemini_mac"],
                       ["claude_desktop"], ["codex_desktop"], ["claude_desktop", "codex_desktop", "codex_cli"]]
        for scopes in choices {
            let data = try macIntent(scopes)
            let approval = try MachineApprovalIntent(data, digest: data.sha256, epoch: "1", policy: .mac)
            let body = try JSONDecoder().decode(WatchValue.self, from: approval.approval.arguments)
            XCTAssertEqual(body["machine"]["workspaces"].array.compactMap { $0["binding_scope"].string }, scopes)
            XCTAssertThrowsError(try MachineApprovalIntent(data, digest: data.sha256, epoch: "1"))
        }
    }

    func testMacApprovalRejectsWorkspaceOutsideProviderSet() throws {
        let foreign = try macIntent(["claude_desktop", "codex_cli"], providers: ["claude"])
        XCTAssertThrowsError(try MachineApprovalIntent(foreign, digest: foreign.sha256, epoch: "1", policy: .mac))
        let reduced = try macIntent(["codex_desktop"], capabilities: ["work_claim"])
        XCTAssertThrowsError(try MachineApprovalIntent(reduced, digest: reduced.sha256, epoch: "1", policy: .mac))
        let cliOnly = try macIntent(["codex_cli"])
        XCTAssertThrowsError(try MachineApprovalIntent(cliOnly, digest: cliOnly.sha256, epoch: "1", policy: .mac))
    }

    func testMacApprovalRejectsChangedProjectOrDigest() throws {
        let scopes = ["claude_desktop", "codex_desktop"]
        let signed = try macIntent(scopes)
        let changed = try macIntent(scopes, changeProject: true)
        XCTAssertThrowsError(try MachineApprovalIntent(changed, digest: signed.sha256, epoch: "1", policy: .mac))
        XCTAssertThrowsError(try MachineApprovalIntent(changed, digest: changed.sha256, epoch: "1", policy: .mac))
    }

    private func macIntent(_ scopes: [String], providers: [String]? = nil, changeProject: Bool = false,
                           capabilities: [String] = ["full"]) throws -> Data {
        var form = MachineApprovalWire.form()
        var body = try XCTUnwrap(form["body"] as? [String: Any])
        let entries = scopes.enumerated().map { index, scope in
            let project = changeProject && index == 1 ? "00000000-0000-4000-8000-000000000016" : "00000000-0000-4000-8000-000000000015"
            return ["id": "workspace-\(index)", "root_ref": "root-\(index)", "project_id": project,
                    "binding_scope": scope, "root_fingerprint": String(repeating: "b", count: 64), "permission": "write",
                    "capabilities": capabilities] as [String: Any]
        }
        let expected = Set(scopes.map { String($0.prefix { $0 != "_" }) }).sorted()
        body["machine"] = ["providers": providers ?? expected, "workspaces": entries,
                           "host": ["computer_id": "00000000-0000-4000-8000-000000000021", "name": "Fixture Mac", "platform": "macos"]]
        form["body"] = body
        return try MachineApprovalWire.encode(form)
    }

    private func assertRefused(
        provider: [String] = ["codex"], workspaceCount: Int = 1, binding: String = "codex_cli",
        capabilities: [String] = ["work_claim"]
    ) throws {
        var value = MachineApprovalWire.form()
        var body = try XCTUnwrap(value["body"] as? [String: Any])
        var machine = try XCTUnwrap(body["machine"] as? [String: Any])
        var workspace = try XCTUnwrap((machine["workspaces"] as? [[String: Any]])?.first)
        workspace["binding_scope"] = binding
        workspace["capabilities"] = capabilities
        machine["workspaces"] = Array(repeating: workspace, count: workspaceCount)
        machine["providers"] = provider
        body["machine"] = machine
        value["body"] = body
        let input = try MachineApprovalWire.encode(value)
        XCTAssertThrowsError(try MachineApprovalIntent(input, digest: input.sha256, epoch: "1"))
    }

}
