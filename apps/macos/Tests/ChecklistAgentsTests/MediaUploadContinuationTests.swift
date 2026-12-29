import ChecklistTestFixtures
import Foundation
import XCTest
@testable import ChecklistMedia
@testable import ChecklistOwner
@testable import ChecklistTransport

@MainActor
final class MediaUploadContinuationTests: XCTestCase {
    func testRetainedReservationReissuesExactPutAndRecoversCommit() async throws {
        let file = try sourceFile()
        let scenario = try IntakeUploadFixture(file, mode: .available)
        let fixture = try OwnerFixture(route: scenario.respond)
        try await fixture.withSession { _ in
            defer { scenario.assertRequests(fixture, reissues: 1, puts: 1, commits: 1) }
            fixture.device.permit(2)
            let upload = makeUpload(file, fixture)
            await assertNoInitialGrant(upload)
            let resumed = makeUpload(file, fixture)
            do {
                _ = try await resumed.readSource()
                XCTFail("The accepted commit must remain pending until its exact receipt is read.")
            } catch ClientError.outcomeUnknown(let id) {
                XCTAssertEqual(id, scenario.commits.values.first)
            }
            let restored = makeUpload(file, fixture)
            let source = try await restored.readSource()
            XCTAssertEqual(source["object_id"].string, IntakeUploadFixture.object)
            try await restored.acknowledge()
            let basis = try JSONEncoder().encode(["round", file.lastPathComponent, scenario.bytes.ownerDigest])
            let reserve = try await fixture.client.featureCommand(for: .init(projectID: "p", form: "intake-reserve:" + basis.ownerDigest))
            let commit = try await fixture.client.featureCommand(for: .init(projectID: "p", form: "intake-commit:" + IntakeUploadFixture.upload))
            XCTAssertNil(reserve)
            XCTAssertNil(commit)
        }
    }

    func testReissueRejectsChangedObjectAndRefusedScopeBeforePut() async throws {
        for mode in [IntakeUploadFixture.Mode.changed, .wrongStaging, .refused, .wrongCommand, .missingReceipt] {
            let file = try sourceFile()
            let scenario = try IntakeUploadFixture(file, mode: mode)
            let fixture = try OwnerFixture(route: scenario.respond)
            try await fixture.withSession { _ in
                defer { scenario.assertRequests(fixture, reissues: 1, puts: 0, commits: 0) }
                fixture.device.permit()
                let upload = makeUpload(file, fixture)
                await assertNoInitialGrant(upload)
                do {
                    _ = try await upload.readSource()
                    XCTFail("A reissue must match the original signed reservation.")
                } catch WatchIssue.changed {
                    XCTAssertTrue(mode == .changed || mode == .wrongStaging)
                } catch ClientError.refused(let status, let code) {
                    XCTAssertEqual(status, mode == .refused ? 403 : 404)
                    XCTAssertEqual(code, mode == .refused ? "SCOPE_DENIED" : "NOT_FOUND")
                } catch ClientError.invalidResponse {
                    XCTAssertEqual(mode, .wrongCommand)
                }
            }
        }
    }

    func testUnsupportedReissueStopsWithoutAnotherReserveOrPut() async throws {
        for status in [404, 501] {
            let file = try sourceFile()
            let scenario = try IntakeUploadFixture(file, mode: .unsupported(status))
            let fixture = try OwnerFixture(route: scenario.respond)
            try await fixture.withSession { _ in
                fixture.device.permit()
                let upload = makeUpload(file, fixture)
                for _ in 0..<3 { await assertNoInitialGrant(upload) }
                scenario.assertRequests(fixture, reissues: 1, puts: 0, commits: 0)
            }
        }
    }

    func testClosedRoundFencesReissueBeforeTransfer() async throws {
        let file = try sourceFile()
        let scenario = try IntakeUploadFixture(file, mode: .available)
        let fixture = try OwnerFixture(route: scenario.respond)
        try await fixture.withSession { _ in
            fixture.device.permit()
            let upload = makeUpload(file, fixture)
            await assertNoInitialGrant(upload)
            scenario.closed.add(true)
            do {
                _ = try await upload.readSource()
                XCTFail("The original round is no longer accepting files.")
            } catch WatchIssue.changed {}
            scenario.assertRequests(fixture, reissues: 0, puts: 0, commits: 0)
        }
    }

    private func sourceFile() throws -> URL {
        URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("ChecklistOwnerActionsTests/Fixtures/mixed-draft-publication.json")
    }

    private func makeUpload(_ file: URL, _ fixture: OwnerFixture) -> MediaIntakeUpload {
        MediaIntakeUpload(api: .init(client: fixture.client, project: "p"), roundID: "round", file: file)
    }

    private func assertNoInitialGrant(_ upload: MediaIntakeUpload) async {
        do {
            _ = try await upload.readSource()
            XCTFail("There is no fresh PUT grant on the current receipt.")
        } catch ClientError.invalidResponse {} catch { XCTFail("Unexpected result: \(error)") }
    }
}

private struct IntakeUploadFixture: Sendable {
    enum Mode: Equatable, Sendable {
        case available, changed, wrongStaging, refused, wrongCommand, missingReceipt, unsupported(Int)
    }

    static let reservePath = "/v1/projects/p/uploads"
    static let upload = "ca9314cc-6b2f-4df9-9790-169528507c17"
    static let stagingPath = "/checklist-managed/staging/\(upload)/mixed-draft-publication.json"
    static let object = "db9b96d0-e566-42b3-bbc5-74505b5ae25b"
    static let series = "1e9123fc-3cfb-4e31-a161-07c1ba0f62da"
    static let originalDeadline = "2099-12-07T08:50:00Z"

    let bytes: Data
    let mode: Mode
    let reservations = Record<String>()
    let commits = Record<String>()
    let closed = Record<Bool>()

    init(_ file: URL, mode: Mode) throws {
        bytes = try Data(contentsOf: file)
        self.mode = mode
    }

    var reissuePath: String { Self.reservePath + "/" + Self.upload + "/reissue" }
    var commitPath: String { Self.reservePath + "/" + Self.upload + "/commit" }

    func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) -> Bool {
        switch request.path {
        case "/v1/queries/media_round_header":
            let state = closed.values.isEmpty ? "draft" : "closed"
            OwnerFixture.respond(reply, data: ["id": "round", "project_id": "p", "state": state])
        case Self.reservePath:
            reservations.add(command(request))
            XCTAssertEqual(request.fields["sha256"] as? String, bytes.ownerDigest)
            OwnerFixture.accept(request, using: service, reply, data: receipt)
        case reissuePath: reissue(request, reply, service)
        case Self.stagingPath: put(request, reply)
        case commitPath: commit(request, reply, service)
        default: return recover(request, reply)
        }
        return true
    }

    private func command(_ request: LoopbackHTTPS.Request) -> String { request.headers["checklist-command-id"] ?? "" }

    private var receipt: [String: Any] {
        ["upload_id": Self.upload, "object_id": Self.object, "object_series_id": Self.series, "object_version": 3,
         "size": bytes.count, "sha256": bytes.ownerDigest, "expires_at": Self.originalDeadline, "state": "reserved"]
    }

    private var published: [String: Any] {
        var data = receipt
        data["state"] = "published"
        return data
    }

    private func reissue(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) {
        XCTAssertEqual(request.method, "POST")
        XCTAssertNil(request.query)
        XCTAssertNil(request.headers["checklist-command-id"])
        XCTAssertTrue(request.headers["authorization"]?.hasPrefix("Bearer ") == true)
        XCTAssertEqual(Set(request.fields.keys), ["reservation_command_id", "object_version", "sha256"])
        XCTAssertEqual(request.fields["reservation_command_id"] as? String, reservations.values.first)
        XCTAssertEqual(request.fields["object_version"] as? Int, 3)
        XCTAssertEqual(request.fields["sha256"] as? String, bytes.ownerDigest)
        switch mode {
        case .unsupported(let code): reply.send(code)
        case .refused: reply.json(403, ["error": ["code": "SCOPE_DENIED"]], headers: ["Cache-Control": "no-store"])
        case .missingReceipt: reply.json(404, ["error": ["code": "NOT_FOUND"]], headers: ["Cache-Control": "no-store"])
        case .available, .changed, .wrongStaging, .wrongCommand: grant(reply, service: service)
        }
    }

    private func grant(_ reply: LoopbackHTTPS.Reply, service: ScriptedService) {
        let id = mode == .wrongCommand ? Self.upload : reservations.values.first ?? ""
        var replacement = receipt
        if mode == .changed { replacement["expires_at"] = "2099-12-07T08:51:00Z" }
        let path = mode == .wrongStaging ? Self.stagingPath.replacingOccurrences(of: Self.upload, with: Self.series) : Self.stagingPath
        replacement["transfer"] = [
            "url": "\(service.origin)\(path)?grant=reissued",
            "expires_at": Date().addingTimeInterval(120).ISO8601Format(),
            "headers": ["content-length": String(bytes.count), "x-amz-checksum-sha256": bytes.ownerDigest,
                        "x-checklist-grant": Self.series],
        ]
        reply.json(["reservation_command_id": id, "data": replacement], headers: ["Cache-Control": "no-store"])
    }

    private func put(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) {
        XCTAssertEqual(request.method, "PUT")
        XCTAssertEqual(request.query, "grant=reissued")
        XCTAssertNil(request.headers["authorization"])
        XCTAssertEqual(request.body, bytes)
        reply.send(200)
    }

    private func commit(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, _ service: ScriptedService) {
        guard service.verifiesCommand(request, projectIDInBody: true) else {
            OwnerFixture.refuseOwnerProof(reply)
            return
        }
        XCTAssertEqual(request.fields["upload_id"] as? String, Self.upload)
        commits.add(command(request))
        reply.json(202, ["command_id": command(request), "command_outcome": "accepted", "operation_id": Self.series],
                   headers: ["Cache-Control": "no-store"])
    }

    private func recover(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        guard request.method == "GET", request.path.hasPrefix("/v1/commands/"),
              let id = request.path.split(separator: "/").last.map(String.init) else { return false }
        if reservations.values.contains(id) {
            reply.json(OwnerFixture.receipt(id, data: receipt), headers: ["Cache-Control": "no-store"])
        } else if commits.values.contains(id) {
            reply.json(OwnerFixture.receipt(id, data: published), headers: ["Cache-Control": "no-store"])
        } else { return false }
        return true
    }

    func assertRequests(_ fixture: OwnerFixture, reissues: Int, puts: Int, commits: Int) {
        XCTAssertEqual(fixture.requests(Self.reservePath).count, 1)
        XCTAssertEqual(fixture.requests(reissuePath).count, reissues)
        XCTAssertEqual(fixture.requests(Self.stagingPath).count, puts)
        XCTAssertEqual(fixture.requests(commitPath).count, commits)
    }
}
