@testable import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistTransport

extension TransportTests {
    func testRichNoteKeepsWireObjectAndSignsCanonicalCompanionText() throws {
        let arguments = Data(#"{"project_id":"p","task_id":"t","body":"Exact","content":{"z":2,"a":"/"}}"#.utf8)
        let intent = OwnerIntent(method: "message_send", target: .init(projectID: "p", form: "t"),
                                 arguments: arguments, bodyFields: .init(projectID: true))
        let parts = try intent.parts()
        let wire = try XCTUnwrap(JSONSerialization.jsonObject(with: parts.wire) as? [String: Any])
        let signed = try XCTUnwrap(JSONSerialization.jsonObject(with: parts.normalized) as? [String: Any])
        XCTAssertEqual(wire["project_id"] as? String, "p")
        XCTAssertEqual((wire["content"] as? [String: Any])?["a"] as? String, "/")
        XCTAssertNil(signed["project_id"])
        XCTAssertEqual(signed["content"] as? String, #"{"a":"/","z":2}"#)
    }

    func testMediaChunkUsesPlanCommandIDAndNeverMintsAnAdmission() async throws {
        let ids = (project: "p", operation: UUID().uuidString.lowercased(), chunk: UUID().uuidString.lowercased(),
                   command: UUID().uuidString.lowercased())
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        service.install(on: server) { request, reply in
            guard request.path == "/v1/commands/media_bulk_apply" else { return false }
            guard request.headers["checklist-command-admission"] == nil,
                  request.headers["checklist-command-id"] == ids.command,
                  request.fields["command_id"] as? String == ids.command,
                  request.fields["chunk_id"] as? String == ids.chunk,
                  request.fields["operation_id"] as? String == ids.operation,
                  service.verifiesCommand(request, projectIDInBody: true, commandIDInBody: true) else {
                reply.json(403, ["error": ["code": "FORBIDDEN"]])
                return true
            }
            reply.json(["command_id": ids.command, "command_outcome": "committed", "data": ["id": ids.chunk]])
            return true
        }
        let client = server.client(storage: MemoryVault(), device: device)
        try await pair(client, device: device, service: service)
        let watch = try await live(client)
        defer { watch.cancel() }
        device.permit()
        let receipt = try await client.sendReservedMediaChunk(project: ids.project, operation: ids.operation,
                                                              chunk: ids.chunk, commandID: ids.command, verifyTarget: {})
        XCTAssertEqual(receipt.id, ids.command)
        XCTAssertTrue(receipt.terminal)
        XCTAssertFalse(server.requests.contains { $0.path == "/v1/command-admissions" })
        await client.close()
    }
}
