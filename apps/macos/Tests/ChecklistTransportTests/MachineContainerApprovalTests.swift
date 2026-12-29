import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistTransport

final class MachineContainerApprovalTests: XCTestCase {
    func testPreparedIssuerIntentsPassOnlyTheContainerPolicy() throws {
        let folder = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .appendingPathComponent("../../../../.local/server/reports/10A-container-issuers").standardized
        let names = ["agent-claude-1-claude", "agent-codex-1-codex", "t3code-claude", "t3code-codex"]
        let files = names.map { folder.appendingPathComponent("\($0).intent.json") }
        guard files.allSatisfy({ FileManager.default.fileExists(atPath: $0.path) }) else {
            throw XCTSkip("The private prepared issuer intents are not in this checkout.")
        }
        for file in files {
            let data = try Data(contentsOf: file)
            let digest = try CanonicalJSON.encode(data).sha256
            let approval = try MachineApprovalIntent(data, digest: digest, epoch: "1", policy: .container)
            let body = try JSONDecoder().decode(WatchValue.self, from: approval.approval.arguments)
            XCTAssertEqual(body["machine"]["workspaces"].array.count, 5, file.lastPathComponent)
            XCTAssertThrowsError(try MachineApprovalIntent(data, digest: digest, epoch: "1", policy: .cli))
            XCTAssertThrowsError(try MachineApprovalIntent(data, digest: digest, epoch: "1", policy: .mac))
        }
    }

    func testContainerPolicyAcceptsOneProviderAndOneToThirtyTwoWorkspaces() throws {
        for provider in ["claude", "codex", "gemini"] {
            for count in [1, 5, 32] {
                let data = try ContainerShape(provider: provider, count: count).encoded()
                XCTAssertNoThrow(try MachineApprovalIntent(data, digest: data.sha256, epoch: "1", policy: .container))
                XCTAssertThrowsError(try MachineApprovalIntent(data, digest: data.sha256, epoch: "1", policy: .cli))
                XCTAssertThrowsError(try MachineApprovalIntent(data, digest: data.sha256, epoch: "1", policy: .mac))
            }
        }
        let read = try ContainerShape(permission: "read", capabilities: ["work_claim"]).encoded()
        XCTAssertNoThrow(try MachineApprovalIntent(read, digest: read.sha256, epoch: "1", policy: .container))
    }

    func testContainerPolicyRefusesOtherShapes() throws {
        try assertRefused(ContainerShape(count: 0))
        try assertRefused(ContainerShape(count: 33))
        try assertRefused(ContainerShape(count: 2, scopes: ["codex_container", "codex_cli"]))
        try assertRefused(ContainerShape(provider: "claude", scopes: ["codex_container"]))
        try assertRefused(ContainerShape(count: 2, providers: ["claude", "codex"], scopes: ["claude_container", "codex_container"]))
        try assertRefused(ContainerShape(provider: "unknown_provider"))
        for scope in ["codex_cli", "codex_desktop", "claude_container", "codex_container_extra"] {
            try assertRefused(ContainerShape(scopes: [scope]))
        }
        try assertRefused(ContainerShape(count: 2, duplicate: "id"))
        try assertRefused(ContainerShape(count: 2, duplicate: "root_ref"))
        try assertRefused(ContainerShape(permission: "admin"))
        try assertRefused(ContainerShape(capabilities: ["owner_pairing"]))
        try assertRefused(ContainerShape(capabilities: ["full", "work_claim"]))
    }

    func testCLIAndMacIntentsStayOutsideTheContainerPolicy() throws {
        let cli = try MachineApprovalWire.encode(MachineApprovalWire.form())
        XCTAssertNoThrow(try MachineApprovalIntent(cli, digest: cli.sha256, epoch: "1", policy: .cli))
        XCTAssertThrowsError(try MachineApprovalIntent(cli, digest: cli.sha256, epoch: "1", policy: .container))
        let desktop = try ContainerShape(provider: "claude", scopes: ["claude_desktop"]).encoded()
        XCTAssertThrowsError(try MachineApprovalIntent(desktop, digest: desktop.sha256, epoch: "1", policy: .container))
    }

    private func assertRefused(_ shape: ContainerShape, line: UInt = #line) throws {
        let data = try shape.encoded()
        XCTAssertThrowsError(try MachineApprovalIntent(data, digest: data.sha256, epoch: "1", policy: .container), line: line)
    }
}

private struct ContainerShape {
    var provider = "codex"
    var count = 1
    var providers: [String]?
    var scopes: [String]?
    var duplicate: String?
    var permission = "write"
    var capabilities = ["full"]

    func encoded() throws -> Data {
        var form = MachineApprovalWire.form()
        var body = form["body"] as? [String: Any] ?? [:]
        body["machine"] = ["providers": providers ?? [provider], "workspaces": (0..<count).map(workspace)]
        form["body"] = body
        return try MachineApprovalWire.encode(form)
    }

    private func workspace(_ index: Int) -> [String: Any] {
        var entry: [String: Any] = [
            "id": "workspace-\(index)", "root_ref": "root-\(index)",
            "project_id": String(format: "00000000-0000-4000-8000-%012d", index + 1),
            "root_fingerprint": String(repeating: "b", count: 64),
            "binding_scope": scopes.map { $0[index % $0.count] } ?? "\(provider)_container",
            "permission": permission, "capabilities": capabilities,
        ]
        if let duplicate, index > 0 { entry[duplicate] = duplicate == "id" ? "workspace-0" : "root-0" }
        return entry
    }
}
