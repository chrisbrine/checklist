import Foundation
import XCTest
@testable import ChecklistOwner
@testable import ChecklistTransport

package final class OwnerFixture: @unchecked Sendable {
    package typealias Route = @Sendable (LoopbackHTTPS.Request, LoopbackHTTPS.Reply, ScriptedService) -> Bool
    package let server: LoopbackHTTPS
    package let device: SoftwareDevice
    package let service: ScriptedService
    package let client: ChecklistClient
    package let vault = MemoryVault()
    private let signing: any DeviceSigning

    package init(onPresence: @escaping @Sendable () -> Void = {}, route: @escaping Route) throws {
        let server = try LoopbackHTTPS()
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        self.server = server
        self.device = device
        self.service = service
        let signing = PresenceDevice(device: device, onPresence: onPresence)
        self.signing = signing
        client = server.client(storage: vault, device: signing)
        service.install(on: server) { request, reply in
            if request.method == "POST", request.path == "/v1/command-admissions" {
                reply.json(["command_id": UUID().uuidString.lowercased(),
                            "command_admission": ScriptedService.randomSecret()], headers: ["Cache-Control": "no-store"])
                return true
            }
            return route(request, reply, service)
        }
    }

    package func reopen() async throws -> ChecklistClient {
        let replacement = server.client(storage: vault, device: signing)
        _ = try await replacement.probe()
        device.permit()
        try await replacement.refresh()
        return replacement
    }

    package func pairClient() async throws -> ChecklistClient {
        _ = try await client.probe()
        device.permit()
        try await client.pair(approvalID: service.approval, code: service.code, confirmedServerID: service.serverID)
        return client
    }

    package func withSession(isolation: isolated (any Actor)? = #isolation,
                     _ test: (InstallationScope) async throws -> Void) async throws {
        defer { server.close() }
        let client = try await pairClient()
        let stream = try await startStream(client)
        do {
            try await test(client.currentScope())
        } catch {
            stream.cancel()
            _ = await stream.result
            await client.close()
            throw error
        }
        stream.cancel()
        _ = await stream.result
        await client.close()
    }

    package func startStream(_ client: ChecklistClient) async throws -> Task<Void, any Error> {
        let phases = Record<StreamStatus>()
        let stream = Task { try await client.watch(apply: { _, _, _ in }, status: { _ = phases.add($0) }) }
        let deadline = ContinuousClock.now + .seconds(6)
        while !phases.values.contains(.current) && ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(15))
        }
        guard phases.values.contains(.current) else { stream.cancel(); throw ClientError.offline }
        return stream
    }

    package func requests(_ path: String) -> [LoopbackHTTPS.Request] { server.requests.filter { $0.path == path } }

    package struct CommandCounts: Equatable {
        package let admissions: Int
        package let commands: Int
        package let journal: Int
    }

    package func commandCounts() async throws -> CommandCounts {
        let admissions = requests("/v1/command-admissions").count
        let commands = server.requests.filter { $0.path.hasPrefix("/v1/commands/") }.count
        let journal = try await client.pendingCommandIDs().count
        return CommandCounts(admissions: admissions, commands: commands, journal: journal)
    }

    /// A repeated press while the reply is held must still produce just one admission and one signed request.
    @MainActor
    @discardableResult
    package func checkSingleCommand(
        _ action: OwnerAction, perform: @MainActor (String) async throws -> OwnerResult
    ) async throws -> LoopbackHTTPS.Request {
        let path = "/v1/commands/" + action.intent.method
        let count = requests(path).count
        let admissions = requests("/v1/command-admissions").count
        device.permit()
        let result = try await perform(path)
        guard case .committed(let id, _) = result else {
            XCTFail("Expected a committed receipt for \(path)")
            throw ClientError.invalidResponse
        }
        let sent = try XCTUnwrap(requests(path).last)
        XCTAssertEqual(sent.headers["checklist-command-id"], id, path)
        XCTAssertEqual(requests(path).count, count + 1, path)
        XCTAssertEqual(requests("/v1/command-admissions").count, admissions + 1, path)
        return sent
    }

    package static func respond(_ reply: LoopbackHTTPS.Reply, data: [String: Any]) {
        reply.json(["data": data], headers: ["Cache-Control": "no-store"])
    }

    package static func refuseOwnerProof(_ reply: LoopbackHTTPS.Reply) {
        reply.json(403, ["error": ["code": "OWNER_PROOF_REFUSED", "details": [:]]],
                   headers: ["Cache-Control": "no-store"])
    }

    package static func accept(_ request: LoopbackHTTPS.Request, using service: ScriptedService,
                               _ reply: LoopbackHTTPS.Reply, data: [String: Any], allowed: Bool = true) {
        let id = request.headers["checklist-command-id"] ?? ""
        guard service.verifiesCommand(request, projectIDInBody: true) else {
            refuseOwnerProof(reply)
            return
        }
        guard allowed else {
            reply.json(412, receipt(id, data: [:], code: "TARGET_CHANGED"))
            return
        }
        reply.json(receipt(id, data: data))
    }

    package static func receipt(_ id: String, data: [String: Any], code: String? = nil) -> [String: Any] {
        if let code { return ["command_id": id, "command_outcome": "rejected", "error": ["code": code]] }
        return ["command_id": id, "command_outcome": "committed", "data": data]
    }
}

/// What goes wrong with one try to read a file. `late`: the transfer server gets a permit that has just ended.
public enum FileFault: Sendable { case refused(Int, String), cut, late }

/// The first tries go wrong as the list says, and every later one is answered by the network itself.
public final class FileTrouble: Sendable {
    public let permits = Record<String>()
    private let faults: [FileFault], size: Int

    public init(_ faults: [FileFault], size: Int) { (self.faults, self.size) = (faults, size) }

    public func answer(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        let noStore = ["Cache-Control": "no-store"], isSigned = request.path == "/v1/commands/attachment_read"
        let isPermit = isSigned || request.path == "/v1/commands/media_original_read"
        if isPermit { permits.add(request.path) }
        let at = permits.values.count - 1
        guard isPermit || request.path.hasPrefix("/checklist-managed/"), faults.indices.contains(at) else { return false }
        switch faults[at] {
        case .refused(let status, let code) where isPermit:
            let receipt = OwnerFixture.receipt(request.headers["checklist-command-id"] ?? "", data: [:], code: code)
            reply.json(status, isSigned ? receipt : ["error": ["code": code]], headers: noStore)
        case .late where !isPermit: reply.send(403, headers: noStore)
        case .cut where !isPermit:
            reply.start(200, headers: noStore.merging(["Content-Length": String(size), "Connection": "close"]) { old, _ in old })
            reply.write(Data(count: size / 2))
            reply.end()
        default: return false
        }
        return true
    }
}

private struct PresenceDevice: DeviceSigning {
    let device: SoftwareDevice
    let onPresence: @Sendable () -> Void

    func publicKey(in installation: OwnerInstallation) throws -> Data { try device.publicKey(in: installation) }
    func checkSigning(in installation: OwnerInstallation) throws { try device.checkSigning(in: installation) }

    func authorizeSigning(in installation: OwnerInstallation, ownerAction: Bool) async throws -> sending DeviceSigner {
        if ownerAction { onPresence() }
        return try await device.authorizeSigning(in: installation, ownerAction: ownerAction)
    }
}

public func wire(_ fields: [String: Any]) throws -> WatchValue {
    try JSONDecoder().decode(WatchValue.self, from: JSONSerialization.data(withJSONObject: fields))
}

public let fixtureDigest = String(repeating: "a", count: 64)

public func fixtureEntry(_ kind: String, _ id: String, status: String = "open") -> [String: Any] {
    ["kind": kind, "id": id, "project_id": "p", "project_name": "Fixture project", "title": "Owner action",
     "status": status, "task_id": "t", "task_key": "PX-1", "requester_display": "Fixture requester"]
}

public func requestRow(revision: Int = 11, form: Int = 7, target: String = "manifest", withReview: Bool = true) -> [String: Any] {
    var row: [String: Any] = [
        "id": "request-1", "project_id": "p", "task_id": "t", "title": "Verify exact submission",
        "revision": revision, "form_revision": form, "form_identity": "form-\(form)", "state": "pending",
        "requester_session_id": "requester", "requester_authorization_generation": "2",
        "owner_actions": ["answer", "partial", "clarification", "cannot_do", "snooze", "cancel"],
        "questions": [
            ["id": "notes", "type": "text", "prompt": "What did you see?", "required": true],
            ["id": "check", "type": "check", "prompt": "Did it pass?", "required": true],
            ["id": "choice", "type": "choice", "prompt": "Which item?", "required": false,
             "options": [["id": "one", "label": "First"], ["id": "two", "label": "Second"]]],
        ],
        "file_requests": [["id": "support", "kind": "file", "prompt": "Add a supporting file", "required": false]],
    ]
    if withReview {
        row["review_request_id"] = "review-1"
        row["target_manifest_id"] = target
        row["target_attachment_id"] = "proof"
        row["target_sha256"] = fixtureDigest
    }
    return row
}

public func reviewContext(target: String = "manifest", attachmentVersion: Int = 3) -> [String: Any] {
    [
        "task": ["id": "t", "project_id": "p", "revision": 13],
        "review_request": ["id": "review-1", "revision": 2, "target_manifest_id": target],
        "target_manifest": ["id": target, "sha256": fixtureDigest],
        "direction_cursor": "observed-direction",
        "inspection_targets": [["project_id": "p", "task_id": "t", "attachment_id": "proof",
                                "sha256": fixtureDigest, "attachment_revision": 5,
                                "object_version": attachmentVersion, "name": "Synthetic evidence"]],
    ]
}

package func reviewEntry() throws -> InboxEntry {
    var row = fixtureEntry("review", "review-1")
    row["request_id"] = "request-1"
    return try InboxEntry(wire(row))
}

public func mediaEntry(_ id: String = "selected", state: String = "draft", target: String? = nil) -> [String: Any] {
    var row = fixtureEntry("media", id)
    row["round_id"] = "round"
    row["target_id"] = target ?? "draft-\(id)"
    row["round_state"] = state
    row["review_in_draft"] = true
    row["publication_ready"] = true
    return row
}
