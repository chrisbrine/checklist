import Foundation
import XCTest
@testable import ChecklistIntegrations

final class IntegrationsHTTPClientTests: XCTestCase {
    func testStageCredentialUsesNonJournaledChannelAndClosedConnectBody() async throws {
        let recorded = RecordedCalls()
        let bridge = IntegrationsTransportBridge(
            read: { req in recorded.reads.append(req); return Data("{\"data\":{\"providers\":[]}}".utf8) },
            stageCredential: { body in recorded.stagedBodies.append(body); return Data("{\"data\":{\"credential_handle\":\"hdl_once_1\"}}".utf8) },
            command: { req in
                recorded.commands.append(req)
                let reply = """
                {"connection":{"id":"c1","provider_id":"github","account_display":"acme-bot","state":"active","revision":1}}
                """
                return IntegrationsCommandReply(commandID: "cmd-1", outcome: "succeeded", data: Data(reply.utf8))
            }
        )
        let client = IntegrationsHTTPClient(bridge: bridge)
        let rawToken = "ghp_TEST_TOKEN_NON_JOURNALED_999"
        let staged = try await client.stageCredential(CredentialStageRequest(providerID: "github", methodKind: .token, secretPayload: rawToken))
        XCTAssertEqual(staged.credentialHandle, "hdl_once_1")
        XCTAssertEqual(recorded.stagedBodies.count, 1)
        XCTAssertTrue(recorded.commands.isEmpty)

        let connectReq = ConnectAccountRequest(providerID: "github", setupMethod: .token, credentialHandle: staged.credentialHandle)
        let response = try await client.connect(connectReq)
        XCTAssertEqual(response.connection.accountDisplay, "acme-bot")
        let commandJSON = String(decoding: recorded.commands[0].arguments, as: UTF8.self)
        XCTAssertTrue(commandJSON.contains("hdl_once_1"))
        XCTAssertFalse(commandJSON.contains(rawToken))
        XCTAssertFalse(commandJSON.contains("\"inputs\""))
    }

    func testQueriesMatchExactCL751ServerSchemas() async throws {
        let recorded = RecordedCalls()
        let client = IntegrationsHTTPClient(bridge: makeRoutingBridge(recorded: recorded))

        var scopeReq = ScopesListRequest(connectionID: "conn-1", projectID: "p-1", query: "sudoku", cursor: "c1", limit: 20)
        scopeReq.gitRemotes = ["origin=https://github.com/acme/sudoku.git", "upstream=git@github.com:org/sudoku.git"]
        let page = try await client.fetchScopes(scopeReq)
        XCTAssertEqual(page.nextCursor, "c2")
        XCTAssertEqual(recorded.reads.last?.path, ["v1", "queries", "integration_scopes_list"])
        let sentRemotes = recorded.reads.last?.queryItems.filter { $0.name == "git_remotes" }.compactMap(\.value) ?? []
        XCTAssertEqual(sentRemotes, ["origin=https://github.com/acme/sudoku.git", "upstream=git@github.com:org/sudoku.git"])

        let preview = try await client.previewLink(LinkPreviewRequest(projectID: "p-1", connectionID: "conn-1", externalScope: "acme/sudoku"))
        XCTAssertEqual(preview.matchingCount, 18)
        let previewNames = Set(recorded.reads.last?.queryItems.map(\.name) ?? [])
        XCTAssertTrue(previewNames.contains("project_id"))
        XCTAssertFalse(previewNames.contains("start_mode"))
    }

    func testCommandsMatchExactCL751DenyUnknownFieldsSchemas() async throws {
        let recorded = RecordedCalls()
        let client = IntegrationsHTTPClient(bridge: makeRoutingBridge(recorded: recorded))

        var create = CreateLinkRequest(connectionID: "c1", projectID: "p1", externalScope: "acme/sudoku")
        create.writeBack.setEnabled(true, actionID: "close_on_done")
        _ = try await client.createLink(create)
        let createBody = String(decoding: recorded.commands.last!.arguments, as: UTF8.self)
        XCTAssertEqual(recorded.commands.last?.projectID, "p1")
        XCTAssertFalse(createBody.contains("\"project_id\""))
        XCTAssertTrue(createBody.contains("\"write_back_config\""))
        XCTAssertFalse(createBody.contains("\"action_toggles\""))

        let resumed = try await client.resumeLinks(ResumeLinksRequest())
        XCTAssertEqual(resumed, 3)
        let resumeBody = String(decoding: recorded.commands.last!.arguments, as: UTF8.self)
        XCTAssertTrue(resumeBody.contains("\"confirm_no_competing_instance\":true"))

        let check = try await client.startCheck(StartCheckRequest(scope: .project, projectID: "p1"))
        XCTAssertTrue(check.joined)
        let checkBody = String(decoding: recorded.commands.last!.arguments, as: UTF8.self)
        XCTAssertEqual(checkBody, "{\"scope\":\"project\"}")
        XCTAssertEqual(recorded.commands.last?.projectID, "p1")

        let saved = try await client.saveSettings(SaveIntegrationSettingsRequest(intervalHours: 72, expectedRevision: 3))
        XCTAssertEqual(saved.intervalHours, 72)
        XCTAssertEqual(saved.settingsRevision, 4)

        let recovery = try await client.recoverCommandReceipt(commandID: "cmd-u")
        XCTAssertEqual(recovery, .committed)
    }

    func testUnknownCommandOutcomeThrowsOutcomeUnknownError() async {
        let bridge = IntegrationsTransportBridge(
            read: { _ in Data() }, stageCredential: { _ in Data() },
            command: { _ in IntegrationsCommandReply(commandID: "cmd-lost-42", outcome: "unknown", data: Data()) }
        )
        let client = IntegrationsHTTPClient(bridge: bridge)
        do {
            _ = try await client.resumeLinks(ResumeLinksRequest())
            XCTFail("Expected outcomeUnknown")
        } catch let error as IntegrationsClientError {
            XCTAssertEqual(error, .outcomeUnknown(commandID: "cmd-lost-42"))
        } catch { XCTFail("Unexpected error: \(error)") }
    }

    private func makeRoutingBridge(recorded: RecordedCalls) -> IntegrationsTransportBridge {
        IntegrationsTransportBridge(
            read: { req in recorded.reads.append(req); return Self.cannedReadData(path: req.path.last) },
            stageCredential: { _ in Data() },
            command: { req in recorded.commands.append(req); return Self.cannedCommandReply(method: req.method) },
            recoverCommand: { id in IntegrationsCommandReply(commandID: id, outcome: "committed", data: Data()) }
        )
    }

    private static func cannedReadData(path: String?) -> Data {
        switch path {
        case "integration_scopes_list":
            return Data("{\"connection_id\":\"conn-1\",\"provider_id\":\"github\",\"scopes\":[],\"suggestions\":[],\"next_cursor\":\"c2\",\"has_more\":true}".utf8)
        case "integration_link_preview":
            return Data("{\"matching_count\":18,\"is_lower_bound\":false,\"already_imported\":2,\"per_run_cap\":25}".utf8)
        default:
            return Data("{\"interval_hours\":48,\"settings_revision\":3,\"paused_restore_count\":1}".utf8)
        }
    }

    private static func cannedCommandReply(method: String) -> IntegrationsCommandReply {
        switch method {
        case "integration_link_create":
            let link = "{\"link\":{\"id\":\"l-1\",\"connection_id\":\"c1\",\"project_id\":\"p1\",\"provider_id\":\"github\",\"external_scope\":\"acme/sudoku\",\"scope_display\":\"acme/sudoku\",\"write_back_config\":{\"close_on_done\":true}}}"
            return IntegrationsCommandReply(commandID: "cmd-l", outcome: "succeeded", data: Data(link.utf8))
        case "integration_links_resume":
            return IntegrationsCommandReply(commandID: "cmd-r", outcome: "succeeded", data: Data("{\"resumed_count\":3}".utf8))
        case "integration_check_start":
            return IntegrationsCommandReply(commandID: "cmd-c", outcome: "accepted", data: Data("{\"operation_id\":\"op-9\",\"run_id\":\"run-9\",\"joined\":true}".utf8))
        case "integration_settings_save":
            return IntegrationsCommandReply(commandID: "cmd-s", outcome: "succeeded", data: Data("{\"integration_check_interval_hours\":72,\"settings_revision\":4}".utf8))
        default:
            return IntegrationsCommandReply(commandID: "cmd-u", outcome: "unknown", data: Data())
        }
    }
}

private final class RecordedCalls: @unchecked Sendable {
    var reads: [IntegrationsReadRequest] = []
    var stagedBodies: [Data] = []
    var commands: [IntegrationsCommandRequest] = []
}
