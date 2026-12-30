@testable import ChecklistTestFixtures
import CryptoKit
import Foundation
import Security
import XCTest
@testable import ChecklistTransport

private struct RangeCheck {
    let server: LoopbackHTTPS
    let scope: InstallationScope
    let bytes: Data
    let expiry: Date
    let grantID: String
}

private let uploadSignedQuery = "X-Amz-SignedHeaders=content-length%3Bhost%3Bx-amz-checksum-sha256%3Bx-checklist-grant"

extension TransportTests {
    func testProductionTransferUsesDedicatedPortAndRefusesOtherOrigins() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let origin = try ServerOrigin(ServerOrigin.prefilled)
        let device = SoftwareDevice()
        let service = ScriptedService(origin: origin, fingerprint: device.fingerprint)
        let path = "/checklist-managed/projects/p/document"
        let bytes = Data("synthetic document".utf8)
        service.install(on: server) { request, reply in
            guard request.path == path else { return false }
            reply.send(200, bytes: bytes, headers: ["Cache-Control": "no-store"])
            return true
        }
        let client = server.client(origin: origin, useLocalProxy: true, storage: MemoryVault(), device: device)
        try await pair(client, device: device, service: service)
        let watch = try await live(client)
        defer { watch.cancel() }
        let scope = try await client.currentScope()

        func grant(_ base: String) throws -> TransferGrant {
            let url = try XCTUnwrap(URL(string: base + path + "?grant=fixture"))
            return TransferGrant(url: url, scope: scope, projectID: "p",
                                 payload: .init(bytes: Int64(bytes.count), sha256: bytes.sha256, expiresAt: Date().addingTimeInterval(60)),
                                 headers: ["x-checklist-grant": UUID().uuidString.lowercased()])
        }

        let received = try await client.downloadPreview(grant("https://checklist-objects.nalgrove.home.arpa:9443"))
        XCTAssertEqual(received, bytes)
        for unexpected in ["https://checklist-objects.nalgrove.home.arpa", origin.description] {
            let wrong = try grant(unexpected)
            await assertError(.invalidOrigin) { try await client.downloadPreview(wrong) }
        }
        XCTAssertEqual(server.requests.filter { $0.path == path }.count, 1)
        await client.close()
    }

    func testTransferRevocationDiscardsPartialBytesAndRefusesRedirects() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let vault = MemoryVault()
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let stream = Record<LoopbackHTTPS.Reply>()
        let bytes = Data("synthetic preview".utf8)
        let scopedHeaders = Record<Bool>()
        service.install(on: server) { request, reply in
            switch request.path {
            case "/v1/events":
                reply.stream()
                _ = stream.add(reply)
                reply.write(ActivityFrame.ready("initial-frontier"))
            case "/checklist-managed/projects/p/document":
                _ = scopedHeaders.add(request.headers["authorization"] == nil && request.headers["cookie"] == nil)
                reply.send(200, bytes: bytes, headers: ["Cache-Control": "no-store"])
            case "/checklist-managed/projects/p/redirect":
                reply.send(307, headers: ["Location": "\(server.directOrigin)/checklist-managed/projects/p/document?grant=test"])
            case "/checklist-managed/projects/p/partial":
                _ = scopedHeaders.add(request.headers["authorization"] == nil && request.headers["cookie"] == nil)
                reply.start(200, headers: ["Cache-Control": "no-store", "Content-Length": String(bytes.count)])
                reply.write(Data(bytes.prefix(3)))
                stream.values.last?.write(ActivityFrame.change("revoked", cursor: "grant-fence", project: "p", kind: "grant_revoked"))
            default: return false
            }
            return true
        }
        let client = server.client(storage: vault, device: device)
        try await pair(client, device: device, service: service)
        let watch = try await live(client)
        defer { watch.cancel() }
        let scope = try await client.currentScope()
        func grant(_ name: String) -> TransferGrant {
            TransferGrant(url: URL(string: "\(server.directOrigin)/checklist-managed/projects/p/\(name)?grant=test")!,
                          scope: scope, projectID: "p", payload: .init(bytes: Int64(bytes.count), sha256: bytes.sha256, expiresAt: Date().addingTimeInterval(60)),
                          headers: ["x-checklist-grant": UUID().uuidString.lowercased()])
        }
        let whole = try await client.downloadPreview(grant("document"))
        XCTAssertEqual(whole, bytes)
        let redirect = grant("redirect")
        await assertError(.invalidResponse) { try await client.downloadPreview(redirect) }
        let partial = grant("partial")
        await assertError(.revoked) { try await client.downloadPreview(partial) }
        XCTAssertEqual(scopedHeaders.values, [true, true])
        await client.close()
    }

    func testTransferSendsServerGrantAndRefusesInvalidHeadersBeforeSending() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        // Match the ranged GET in the server signer's exact_headers_are_signed test.
        let path = "/checklist-managed/projects/p/shared/file/s/v1/abc"
        let query = "X-Amz-SignedHeaders=host%3Brange%3Bx-checklist-grant"
        let grantID = "01234567-89ab-4cde-8f01-23456789abcd"
        let range = "bytes=2-4"
        let bytes = Data("cde".utf8)
        let requests = Record<Bool>()
        service.install(on: server) { request, reply in
            guard request.path == path else { return false }
            requests.add(request.method == "GET" && request.query == query &&
                         request.headers["x-checklist-grant"] == grantID && request.headers["range"] == range &&
                         request.headers["cache-control"] == "no-store")
            reply.send(206, bytes: bytes, headers: ["Content-Range": "bytes 2-4/6", "Cache-Control": "no-store"])
            return true
        }
        let client = server.client(storage: MemoryVault(), device: device)
        try await pair(client, device: device, service: service)
        let watch = try await live(client)
        defer { watch.cancel() }
        let scope = try await client.currentScope()
        let url = try XCTUnwrap(URL(string: "\(server.directOrigin)\(path)?\(query)"))
        func grant(_ headers: [String: String]) -> TransferGrant {
            TransferGrant(url: url, scope: scope, projectID: "p",
                          payload: .init(bytes: 3, sha256: bytes.sha256, expiresAt: Date().addingTimeInterval(60), range: 2..<5, objectBytes: 6),
                          headers: headers)
        }

        let received = try await client.downloadPreview(grant(["range": range, "x-checklist-grant": grantID]))
        XCTAssertEqual(received, bytes)

        for unexpected in [
            ["range": range],
            ["range": range, "x-checklist-grant": grantID, "x-checklist-extra": "unexpected"],
            ["range": range, "x-checklist-grant": grantID.uppercased()],
            ["range": range, "x-checklist-grant": grantID, "X-Checklist-Grant": grantID],
            ["range": range, "X-Chec\u{212A}list-Grant": grantID],
            ["range": range, "X-Checklist-Ｇrant": grantID],
            ["Range\u{00A0}": range, "x-checklist-grant": grantID],
            ["Range:": range, "x-checklist-grant": grantID],
        ] {
            XCTAssertThrowsError(try grant(unexpected).request("GET")) { error in
                XCTAssertEqual(error as? ClientError, .invalidRequest)
            }
            await assertError(.invalidRequest) { try await client.downloadPreview(grant(unexpected)) }
        }
        XCTAssertEqual(requests.values, [true])
        await client.close()
    }
}

extension TransportTests {
    func testUploadUsesExactLengthAndRangeSubstitutionIsRefused() async throws {
        let server = try LoopbackHTTPS()
        defer { server.close() }
        let vault = MemoryVault()
        let device = SoftwareDevice()
        let service = ScriptedService(origin: server.directOrigin, fingerprint: device.fingerprint)
        let bytes = Data("synthetic upload".utf8)
        let checksum = Data(SHA256.hash(data: bytes)).base64EncodedString()
        let grantID = UUID().uuidString.lowercased()
        let transmissions = Record<Bool>()
        installUploadFixture(service: service, on: server, bytes: bytes, grantID: grantID, transmissions: transmissions)
        let client = server.client(storage: vault, device: device)
        try await pair(client, device: device, service: service)
        let watching = try await live(client)
        defer { watching.cancel() }
        let scope = try await client.currentScope()
        let folder = try makeScratch("test-transfer")
        defer { retireScratch(folder) }
        let file = folder.appendingPathComponent("upload")
        try bytes.write(to: file)
        let expiry = Date().addingTimeInterval(30)
        let url = try XCTUnwrap(URL(string: "\(server.directOrigin)/checklist-managed/staging/upload/document?\(uploadSignedQuery)"))
        func upload(_ headers: [String: String]) -> TransferGrant {
            TransferGrant(url: url, scope: scope, projectID: "p",
                          payload: .init(bytes: Int64(bytes.count), sha256: bytes.sha256, expiresAt: expiry), headers: headers)
        }
        var uploadHeaders = ["content-length": String(bytes.count), "x-checklist-grant": grantID]
        await assertError(.invalidRequest) { try await client.upload(file, with: upload(uploadHeaders)) }
        XCTAssertTrue(transmissions.values.isEmpty)

        uploadHeaders["x-amz-checksum-sha256"] = checksum
        try await client.upload(file, with: upload(uploadHeaders))
        XCTAssertEqual(transmissions.values, [true])

        let rangeCheck = RangeCheck(server: server, scope: scope, bytes: bytes, expiry: expiry, grantID: grantID)
        try await checkRangeSubstitution(client: client, check: rangeCheck)
        await client.close()
    }

    private func installUploadFixture(
        service: ScriptedService, on server: LoopbackHTTPS, bytes: Data, grantID: String, transmissions: Record<Bool>
    ) {
        let checksum = Data(SHA256.hash(data: bytes)).base64EncodedString()
        service.install(on: server) { request, reply in
            switch request.path {
            case "/checklist-managed/staging/upload/document":
                Self.handleStagedUpload(request, reply, bytes: bytes, checksum: checksum, expected: (grantID, transmissions))
            case "/checklist-managed/projects/p/document":
                Self.handleRangedDocument(request, reply, bytes: bytes)
            default: return false
            }
            return true
        }
    }

    private static func handleStagedUpload(
        _ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply,
        bytes: Data, checksum: String, expected: (grantID: String, transmissions: Record<Bool>)
    ) {
        let exact = request.method == "PUT" && request.query == uploadSignedQuery && request.body == bytes &&
            request.headers["content-length"] == String(bytes.count) &&
            request.headers["x-amz-checksum-sha256"] == checksum &&
            request.headers["x-checklist-grant"] == expected.grantID &&
            request.headers["transfer-encoding"] == nil && request.headers["authorization"] == nil
        _ = expected.transmissions.add(exact)
        reply.send(exact ? 200 : 403, headers: ["Cache-Control": "no-store"])
    }

    private static func handleRangedDocument(
        _ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply, bytes: Data
    ) {
        guard request.headers["range"] == "bytes=0-2", request.headers["authorization"] == nil else {
            reply.send(403)
            return
        }
        let ranged = request.query == "grant=ranged"
        reply.send(ranged ? 206 : 200, bytes: Data(bytes.prefix(3)),
                   headers: ["Cache-Control": "no-store", "Content-Range": "bytes 0-2/\(bytes.count)"])
    }

    private func checkRangeSubstitution(client: ChecklistClient, check: RangeCheck) async throws {
        func range(_ grant: String) -> TransferGrant {
            TransferGrant(
                url: URL(string: "\(check.server.directOrigin)/checklist-managed/projects/p/document?grant=\(grant)")!,
                scope: check.scope, projectID: "p",
                payload: .init(bytes: 3, sha256: Data(check.bytes.prefix(3)).sha256, expiresAt: check.expiry,
                               range: 0..<3, objectBytes: Int64(check.bytes.count)),
                headers: ["Range": "bytes=0-2", "x-checklist-grant": check.grantID]
            )
        }
        let ranged = try await client.downloadPreview(range("ranged"))
        XCTAssertEqual(ranged, Data(check.bytes.prefix(3)))
        await assertError(.integrity) { try await client.downloadPreview(range("substitution")) }
    }
}
