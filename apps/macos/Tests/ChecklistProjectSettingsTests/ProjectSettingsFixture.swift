import ChecklistTestFixtures
import ChecklistOwner
import Foundation
import XCTest
@testable import ChecklistProjectSettings
@testable import ChecklistTransport

final class ProjectSettingsFixture: @unchecked Sendable {
    static let project = "release-workshop"
    static let fileID = "01234567-89ab-4cde-8f01-23456789abcd"
    static let operationID = "ad7346e1-acb1-4f5c-8f65-06c781d050c3"
    static let noStore = ["Cache-Control": "no-store"]

    let server: LoopbackHTTPS
    let service: ScriptedService
    let device: SoftwareDevice
    let client: ChecklistClient

    init() throws {
        server = try LoopbackHTTPS()
        device = SoftwareDevice()
        service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        client = server.client(storage: MemoryVault(), device: device)
    }

    func configure(_ route: @escaping ScriptedService.Extra) {
        service.install(on: server) { request, reply in
            if request.method == "POST", request.path == "/v1/command-admissions" {
                reply.json(["command_id": UUID().uuidString.lowercased(), "command_admission": ScriptedService.randomSecret()],
                           headers: Self.noStore)
                return true
            }
            return route(request, reply)
        }
    }

    func run(isolation: isolated (any Actor)? = #isolation, _ perform: (ProjectSettingsClient) async throws -> Void) async throws {
        defer { server.close() }
        _ = try await client.probe()
        device.permit()
        try await client.pair(approvalID: service.approval, code: service.code, confirmedServerID: service.serverID)
        let phases = Record<StreamStatus>()
        let client = client
        let watch = Task { try await client.watch(apply: { _, _, _ in }, status: { _ = phases.add($0) }) }
        do {
            try await awaitCurrent(phases)
            let channel = try await ProjectSettingsClient(client: client, scope: client.currentScope(), isCurrent: { true })
            try await perform(channel)
        } catch {
            watch.cancel()
            _ = await watch.result
            await client.close()
            throw error
        }
        watch.cancel()
        _ = await watch.result
        await client.close()
    }

    private func awaitCurrent(_ phases: Record<StreamStatus>) async throws {
        let deadline = ContinuousClock.now + .seconds(5)
        while !phases.values.contains(.current) {
            guard ContinuousClock.now < deadline else { throw ClientError.offline }
            try await Task.sleep(for: .milliseconds(15))
        }
    }

    static func row(_ revision: Int = 7) -> [String: Any] {
        ["id": project, "project_id": project, "name": "Release Workshop", "key_prefix": "RW", "icon": "hammer",
         "accent": "purple", "revision": revision, "workspace_label": "Verified machine workspace",
         "policy": ["routing_preset": "shared", "agent_rule_changes": "owner_only"]]
    }

    func catalog(_ reply: LoopbackHTTPS.Reply, revision: Int = 7) {
        reply.json(["data": ["projects": [Self.row(revision)]]], headers: Self.noStore)
    }

    func command(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply,
                 data: [String: Any] = [:], pending: Bool = false) -> Bool {
        guard let id = request.headers["checklist-command-id"],
              service.verifiesCommand(request, projectIDInBody: request.fields["project_id"] != nil) else {
            reply.json(403, ["error": ["code": "OWNER_PROOF_REFUSED"]], headers: Self.noStore)
            return true
        }
        if pending {
            reply.json(202, ["command_id": id, "command_outcome": "accepted", "operation_id": Self.operationID],
                       headers: Self.noStore)
        } else {
            Self.committed(id, reply: reply, data: data)
        }
        return true
    }

    static func committed(_ id: String, reply: LoopbackHTTPS.Reply, data: [String: Any]) {
        reply.json(["command_id": id, "command_outcome": "succeeded", "data": data], headers: noStore)
    }

    func posts(_ route: String) -> [LoopbackHTTPS.Request] {
        server.requests.filter { $0.method == "POST" && $0.path == route }
    }

    static func wire(_ row: [String: Any]) throws -> WatchValue {
        try JSONDecoder().decode(WatchValue.self, from: JSONSerialization.data(withJSONObject: row))
    }
}
