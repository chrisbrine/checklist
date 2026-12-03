#if CHECKLIST_3I_CATALOG_REFERENCE
import ChecklistCore
import ChecklistMCPServer
@testable import ChecklistBridges
import Foundation
import MCP
import XCTest

final class CatalogCases: XCTestCase {
    func testLegacyBridgeCatalog() async throws {
        guard let path = ProcessInfo.processInfo.environment["CHECKLIST_3I_CATALOG_RUN"] else {
            throw XCTSkip("Run through the fixed Swift reference lane")
        }
        let run = URL(fileURLWithPath: path, isDirectory: true)
        let workspace = URL(fileURLWithPath: FileManager.default.currentDirectoryPath)
            .resolvingSymlinksInPath().path
        let nativeID = "a85c9a24-fce8-49ba-a738-67594bb90a67"
        let context = try XCTUnwrap(NativeSessionContext.observed(
            provider: "codex", environment: ["CODEX_THREAD_ID": nativeID],
            currentDirectory: workspace
        ))
        let store = run.appendingPathComponent("store", isDirectory: true)
        try FileManager.default.createDirectory(at: store, withIntermediateDirectories: false)
        let router = try CommandRouter(root: store)
        defer { try? router.closeStore() }
        let owner = Caller(role: "owner", installation: "test-owner", projectIDs: [])
        let project = try router.handle(method: "project_create", params: [
            "command_id": UUID().uuidString.lowercased(), "name": "Catalog Fixture",
            "root_path": run.path
        ], caller: owner)
        let projectID = try XCTUnwrap((project["data"] as? [String: Any])?["id"] as? String)
        var states: [String: Any] = [:]
        for state in ["disconnected", "setup", "enrolled", "reviewer"] {
            // Swift grants a verified review worker the same catalog as an
            // implementer. Its independent review checks run during commands.
            let session = UUID().uuidString.lowercased()
            if state == "enrolled" || state == "reviewer" {
                _ = try router.handle(method: "session_register", params: [
                    "command_id": UUID().uuidString.lowercased(), "project_id": projectID,
                    "session_id": session, "provider": "codex", "role": "worker",
                    "label": "Synthetic catalog comparison"
                ], caller: owner)
            }
            let caller = Caller(role: "worker", installation: "test-worker", projectIDs: [projectID],
                                sessionID: session, workspace: run.path)
            let client = CatalogClient(router: router, caller: caller, setup: state == "setup")
            let environment = BridgeEnvironment(
                makeClient: { _ in client },
                discover: { _ in state == "disconnected" ? .noHost : .available(context) },
                stderr: { _ in },
                serviceJobRunning: { false },
                startService: { XCTFail("The reference must stay in process") }
            )
            let bridge = Bridge(configuration: .init(workspace: workspace), environment: environment)
            _ = try await bridge.connect()
            let result = try await bridge.toolsResult()
            let encoded = try JSONEncoder().encode(result)
            // The setup notice contains the real test process's cwd. Only the
            // notice text changes here, leaving the tool schemas unmodified.
            let sanitized = String(decoding: encoded, as: UTF8.self)
                .replacingOccurrences(of: workspace.replacingOccurrences(of: "/", with: "\\/"),
                                      with: "<verified-workspace>")
                .replacingOccurrences(of: workspace, with: "<verified-workspace>")
            let toolList = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(sanitized.utf8))
                                        as? [String: Any])
            let tools = try XCTUnwrap(toolList["tools"] as? [[String: Any]])
            let names = Set(tools.compactMap { $0["name"] as? String })
            XCTAssertEqual(tools.count, names.count, state)
            switch state {
            case "disconnected": XCTAssertEqual(names, ["service_info"])
            case "setup": XCTAssertEqual(names, ["service_info", "project_create"])
            default: XCTAssertTrue(names.isSuperset(of: ["review_context", "work_submit"]))
            }
            states[state] = [
                "connection_state": state,
                "tools_list": ["jsonrpc": "2.0", "id": 1, "result": toolList]
            ]
        }
        let bytes = try JSONSerialization.data(withJSONObject: states, options: [.sortedKeys])
        try bytes.write(to: run.appendingPathComponent("catalog-states.json"), options: .withoutOverwriting)
    }
}

private struct CatalogClient: BridgeClient {
    // CommandRouter serializes its database access. Bridge uses this only for
    // synchronous reads on its serial executor during the reference test.
    let router: CommandRouter
    let caller: Caller
    let setup: Bool

    func bootstrap(_ nativeContext: [String: Any], timeBudget: TimeInterval?) throws -> [String: Any] {
        if setup {
            return ["data": ["state": "project_setup_required", "native_context_verified": true]]
        }
        return ["data": ["installation": "test-worker"]]
    }

    func call(_ method: String, _ params: [String: Any],
              replyTimeout: TimeInterval?) throws -> [String: Any] {
        XCTAssertEqual(method, "tool_catalog")
        return try router.handle(method: method, params: params, caller: caller)
    }
}
#endif
