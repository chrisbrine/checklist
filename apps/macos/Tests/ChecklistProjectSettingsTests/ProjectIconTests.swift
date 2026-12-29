import ChecklistTestFixtures
import ChecklistOwner
import CryptoKit
import Foundation
import ImageIO
import UniformTypeIdentifiers
import XCTest
@testable import ChecklistProjectSettings
@testable import ChecklistTransport

final class ProjectIconTests: XCTestCase {
    func testUploadWaitsForVerifiedCommitBeforePublishingAndRecoversByRead() async throws {
        let fixture = try ProjectSettingsFixture()
        let png = try Self.image(width: 22, height: 17, format: .png)
        let url = try Self.temporaryImage(png)
        defer { try? FileManager.default.removeItem(at: url) }
        let image = try ProjectIconFile(url)
        let scenario = IconUploadScenario(fixture: fixture, original: png)
        fixture.configure(scenario.reply)

        try await fixture.run { channel in
            let project = ProjectSettingsFixture.project
            let basis = try ProjectRevision(ProjectSettingsFixture.wire(ProjectSettingsFixture.row()), project: project)
            fixture.device.permit(3)
            let started = try await ProjectIconUpload(file: image, basis: basis).start(over: channel)
            guard case .pending(let id, let recover) = started else { return XCTFail("Commit should be pending") }
            XCTAssertEqual(id, scenario.commits.values.first)
            XCTAssertTrue(fixture.posts("/v1/commands/project_icon_import").isEmpty)
            guard case .finished = try await recover(channel) else { return XCTFail("Expected imported icon") }
            XCTAssertEqual(fixture.posts(scenario.commitRoute).count, 1)
            XCTAssertEqual(fixture.posts("/v1/commands/project_icon_import").count, 1)
        }
        XCTAssertEqual(scenario.steps.values, ["reserve", "put", "commit", "lookup", "import"])
        XCTAssertEqual(scenario.exact.values, [true, true, true, true])
    }

    func testRejectsCommitThatNamesAnotherVersion() async throws {
        let fixture = try ProjectSettingsFixture()
        let data = try Self.image(width: 24, height: 24, format: .png)
        let url = try Self.temporaryImage(data)
        defer { try? FileManager.default.removeItem(at: url) }
        let file = try ProjectIconFile(url)
        let scenario = IconUploadScenario(fixture: fixture, original: data, terminalVersion: 2)
        fixture.configure(scenario.reply)

        try await fixture.run { channel in
            let project = ProjectSettingsFixture.project
            let basis = try ProjectRevision(ProjectSettingsFixture.wire(ProjectSettingsFixture.row()), project: project)
            fixture.device.permit(3)
            guard case .pending(_, let recover) = try await ProjectIconUpload(file: file, basis: basis).start(over: channel)
            else { return XCTFail("Commit should be pending") }
            do {
                _ = try await recover(channel)
                XCTFail("A different object version was accepted")
            } catch {
                XCTAssertEqual((error as? ProjectContinuationFailure)?.cause as? ClientError, .integrity)
            }
        }
        XCTAssertEqual(scenario.steps.values, ["reserve", "put", "commit", "lookup"])
    }

    func testValidatesStillFormatLengthAndBothDimensions() throws {
        let stillWebP = try XCTUnwrap(Data(base64Encoded:
            "UklGRjgAAABXRUJQVlA4ICwAAACQAQCdASoCAAIAAgA0JaACdLoAA5gA/u8pR8TxdvIb/6MP/xpH/GkfDmAAAA=="))
        XCTAssertNoThrow(try ProjectIconFile.validate(stillWebP))
        XCTAssertNoThrow(try ProjectIconFile.validate(Self.image(width: 2_048, height: 1, format: .png)))
        XCTAssertNoThrow(try ProjectIconFile.validate(Self.image(width: 2, height: 2, format: .jpeg)))
        XCTAssertThrowsError(try ProjectIconFile.validate(Self.image(width: 2_049, height: 1, format: .png)))
        XCTAssertThrowsError(try ProjectIconFile.validate(Self.image(width: 1, height: 2_049, format: .png)))
        XCTAssertThrowsError(try ProjectIconFile.validate(Self.image(width: 2, height: 2, format: .gif)))
        XCTAssertThrowsError(try ProjectIconFile.validate(Data(repeating: 0, count: ProjectIconFile.maximumBytes + 1)))
        XCTAssertThrowsError(try ProjectIconFile.validate(Data("Not an image".utf8)))
    }

    static func image(width: Int, height: Int, format: UTType) throws -> Data {
        let context = try XCTUnwrap(CGContext(data: nil, width: width, height: height, bitsPerComponent: 8,
                                             bytesPerRow: 0, space: CGColorSpaceCreateDeviceRGB(),
                                             bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue))
        context.setFillColor(red: 0.29, green: 0.31, blue: 0.54, alpha: 1)
        context.fill(CGRect(x: 0, y: 0, width: width, height: height))
        let bytes = NSMutableData()
        let output = try XCTUnwrap(CGImageDestinationCreateWithData(bytes, format.identifier as CFString, 1, nil))
        CGImageDestinationAddImage(output, try XCTUnwrap(context.makeImage()), nil)
        XCTAssertTrue(CGImageDestinationFinalize(output))
        return bytes as Data
    }

    private static func temporaryImage(_ data: Data) throws -> URL {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString + ".png")
        try data.write(to: url, options: [.withoutOverwriting])
        return url
    }
}

private struct IconUploadScenario {
    let fixture: ProjectSettingsFixture
    let original: Data
    var terminalVersion = 1
    let commits = Record<String>()
    let steps = Record<String>()
    let exact = Record<Bool>()

    private var project: String { ProjectSettingsFixture.project }
    private var reserveRoute: String { "/v1/projects/" + project + "/uploads" }
    var commitRoute: String { reserveRoute + "/" + ProjectSettingsFixture.fileID + "/commit" }
    private let transferPath = "/checklist-managed/staging/upload/icon"
    private let objectID = "01234567-89ab-4cde-8f01-234500000000"

    func reply(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        switch request.path {
        case "/v1/projects":
            fixture.catalog(reply)
            return true
        case reserveRoute: return reserve(request, reply)
        case transferPath: return put(request, reply)
        case commitRoute: return commit(request, reply)
        case "/v1/commands/project_icon_import": return publish(request, reply)
        default: return lookup(request, reply)
        }
    }

    private func reserve(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        _ = steps.add("reserve")
        let fields = request.fields
        _ = exact.add(fields["kind"] as? String == "project_icon" && fields["size"] as? Int == original.count &&
                      fields["sha256"] as? String == original.ownerDigest && fields["project_id"] as? String == project)
        var data = object(version: 1, hash: original.ownerDigest, state: "reserved")
        data["transfer"] = [
            "url": fixture.server.directOrigin.description + transferPath + "?grant=icon",
            "expires_at": ISO8601DateFormatter().string(from: Date.now.addingTimeInterval(60)),
            "headers": ["content-length": String(original.count), "x-checklist-grant": ProjectSettingsFixture.fileID,
                        "x-amz-checksum-sha256": Data(SHA256.hash(data: original)).base64EncodedString()]
        ]
        return fixture.command(request, reply, data: data)
    }

    private func put(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        _ = steps.add("put")
        _ = exact.add(request.method == "PUT" && request.body == original && request.headers["authorization"] == nil &&
                      request.headers["x-amz-checksum-sha256"] == Data(SHA256.hash(data: original)).base64EncodedString())
        reply.send(200, headers: ProjectSettingsFixture.noStore)
        return true
    }

    private func commit(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        _ = steps.add("commit")
        _ = exact.add(request.fields["upload_id"] as? String == ProjectSettingsFixture.fileID &&
                      request.fields["project_id"] as? String == project)
        if let id = request.headers["checklist-command-id"] { _ = commits.add(id) }
        return fixture.command(request, reply, pending: true)
    }

    private func publish(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        _ = steps.add("import")
        _ = exact.add(request.fields["staged_upload"] as? String == ProjectSettingsFixture.fileID &&
                      request.fields["expected_revision"] as? Int == 7 && request.fields["project_id"] as? String == project)
        return fixture.command(request, reply, data: ProjectSettingsFixture.row(8))
    }

    private func lookup(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        guard request.method == "GET", let id = commits.values.first, request.path == "/v1/commands/" + id else { return false }
        _ = steps.add("lookup")
        let data = object(version: terminalVersion, hash: String(repeating: "a", count: 64), state: "published")
        ProjectSettingsFixture.committed(id, reply: reply, data: data)
        return true
    }

    private func object(version: Int, hash: String, state: String) -> [String: Any] {
        ["upload_id": ProjectSettingsFixture.fileID, "object_id": objectID, "object_version": version,
         "sha256": hash, "size": original.count, "state": state]
    }
}
