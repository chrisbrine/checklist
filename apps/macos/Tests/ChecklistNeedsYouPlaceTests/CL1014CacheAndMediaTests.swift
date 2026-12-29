import AVFoundation
@testable import ChecklistTestFixtures
import ChecklistTestViews
import Foundation
import os
import XCTest
@testable import ChecklistEvidence
@testable import ChecklistSharedWeb
@testable import ChecklistTransport

@MainActor
final class CL1014CacheAndMediaTests: XCTestCase {
    private func makeBundle() throws -> (root: URL, pin: String) {
        let dir = FileManager.default.temporaryDirectory.appending(path: "cl1014-bundle-\(UUID())")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        addTeardownBlock {
            let trash = FileManager.default.homeDirectoryForCurrentUser.appending(path: ".Trash")
            try? FileManager.default.moveItem(at: dir, to: trash.appending(path: dir.lastPathComponent))
        }
        let assets: [(String, String, Data)] = [
            ("checklist_web_core.js", "text/javascript; charset=utf-8", Data("export default async function() {}".utf8)),
            ("checklist_web_core_bg.wasm", "application/wasm", Data([0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00])),
            ("host.js", "text/javascript; charset=utf-8", Data("export const useHost = h => h;".utf8)),
            ("index.html", "text/html; charset=utf-8", Data("<!doctype html><html><body>ok</body></html>".utf8)),
            ("main.js", "text/javascript; charset=utf-8", Data("export {};".utf8)),
            ("manifest.webmanifest", "application/manifest+json; charset=utf-8", Data("{}".utf8)),
            ("style.css", "text/css; charset=utf-8", Data("body{}".utf8)),
        ]
        var rows: [[String: Any]] = []
        for (name, mime, bytes) in assets {
            try bytes.write(to: dir.appending(path: name))
            rows.append(["path": name, "media_type": mime, "bytes": bytes.count, "sha256": bytes.sha256])
        }
        let manifest = try JSONSerialization.data(withJSONObject: ["schema_version": 1, "files": rows],
                                                  options: [.sortedKeys, .withoutEscapingSlashes])
        try manifest.write(to: dir.appending(path: "asset-manifest.json"))
        return (dir, manifest.sha256)
    }

    func testWebBundleStoreVerifiesOnceOffMainActorAndServesImmutableCachedBytes() async throws {
        let (root, pin) = try makeBundle()
        let before = WebBundleStore.verificationCount
        async let first = WebBundleStore.verify(root: root, pin: pin)
        async let second = WebBundleStore.verify(root: root, pin: pin)
        let (a, b) = await (first, second)
        let third = await WebBundleStore.verify(root: root, pin: pin)
        XCTAssertNotNil(a)
        XCTAssertNotNil(b)
        XCTAssertNotNil(third)
        XCTAssertEqual(WebBundleStore.verificationCount - before, 1, "Concurrent and repeat opens must hash bundle once")
        let snapshot = try XCTUnwrap(a)
        try Data("TAMPERED".utf8).write(to: root.appending(path: "index.html"))
        let cachedBundle = WebBundle(snapshot: snapshot)
        XCTAssertEqual(cachedBundle.reply(for: WebBundle.start).body, Data("<!doctype html><html><body>ok</body></html>".utf8))
        let badPin = await WebBundleStore.verify(root: root, pin: String(repeating: "0", count: 64))
        XCTAssertNil(badPin)
    }

    func testOwnerMediaReadsWithDistinctNamespacesDoNotCancelEachOther() async throws {
        let held = HeldReplies()
        let arrivals = OSAllocatedUnfairLock(initialState: 0)
        let fixture = try OwnerFixture { request, reply, _ in
            guard request.path == "/v1/commands/media_original_read" else { return false }
            arrivals.withLock { $0 += 1 }
            held.answer { OwnerFixture.respond(reply, data: ["lease_id": UUID().uuidString]) }
            return true
        }
        try await fixture.withSession { _ in
            let body = try JSONSerialization.data(withJSONObject: ["project_id": "p", "reference_id": "ref"])
            held.hold()
            let first = Task {
                try await OwnerReadNamespace.$current.withValue("view-a") {
                    try await fixture.client.readMedia(.originalLease, project: "p", body: body)
                }
            }
            let second = Task {
                try await OwnerReadNamespace.$current.withValue("strip-b") {
                    try await fixture.client.readMedia(.originalLease, project: "p", body: body)
                }
            }
            let end = ContinuousClock.now + .seconds(3)
            while arrivals.withLock({ $0 }) < 2, ContinuousClock.now < end {
                try await Task.sleep(for: .milliseconds(10))
            }
            XCTAssertEqual(arrivals.withLock { $0 }, 2, "Both concurrent lease reads must remain in flight")
            held.goOn()
            let (a, b) = try await (first.value, second.value)
            XCTAssertFalse(a.body.isEmpty)
            XCTAssertFalse(b.body.isEmpty)
        }
    }

    func testSharedEvidenceCacheSharesTempFileAndDeletesOnlyAfterLastDiscard() async throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        try await fixture.withSession { scope in
            let digest = Data("media".utf8).sha256
            let key = SharedEvidenceCache.Key(client: fixture.client, scope: scope, project: "p", object: (1, digest, 5))
            actor Counter { var downloads = 0; func inc() { downloads += 1 } }
            let counter = Counter()
            let fetch: @Sendable () async throws -> EvidenceFile = {
                await counter.inc()
                try await Task.sleep(for: .milliseconds(40))
                let dir = FileManager.default.temporaryDirectory.appending(path: "cl1014-shared-\(UUID())")
                try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
                let file = dir.appending(path: "Evidence.mp4")
                try Data("media".utf8).write(to: file)
                return .stagedOriginal(url: file, version: 1, sha256: digest, released: true)
            }
            async let first = SharedEvidenceCache.shared.acquire(key: key, fetch: fetch)
            async let second = SharedEvidenceCache.shared.acquire(key: key, fetch: fetch)
            let (a, b) = try await (first, second)
            XCTAssertEqual(a.url, b.url)
            let downloads = await counter.downloads
            XCTAssertEqual(downloads, 1)
            a.discard()
            try await Task.sleep(for: .milliseconds(40))
            XCTAssertTrue(FileManager.default.fileExists(atPath: b.url.path))
            b.discard()
            let deadline = ContinuousClock.now + .seconds(2)
            while FileManager.default.fileExists(atPath: b.url.path), ContinuousClock.now < deadline {
                try await Task.sleep(for: .milliseconds(20))
            }
            XCTAssertFalse(FileManager.default.fileExists(atPath: b.url.path))
        }
    }

    func testFileBackedVerifiedAssetPreadAndSequentialMovieFrameDecoding() async throws {
        let dir = FileManager.default.temporaryDirectory.appending(path: "cl1014-mov-\(UUID())")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let mov = dir.appending(path: "clip.mov")
        try await writeProRes(mov)
        let raw = try Data(contentsOf: mov)
        let project = PageProject(id: "p", name: "Proj")
        let url = try XCTUnwrap(URL(string: "checklist-app://localhost/v1/web/projects/p1_70/icon/pic?object_version=1&sha256=\(raw.sha256)"))
        let key = try AssetKey(url, project: project)
        let evidence = EvidenceFile.stagedOriginal(url: mov, version: 1, sha256: raw.sha256, released: true)
        let asset = try VerifiedAsset(key: key, file: evidence, expectedSize: Int64(raw.count))
        XCTAssertEqual(asset.count, raw.count)
        XCTAssertEqual(try asset.slice(0..<8), raw[0..<8])
        XCTAssertEqual(asset.response("bytes=-4").body, raw.suffix(4))
        XCTAssertEqual(asset.response("bytes=\(raw.count - 3)-\(raw.count + 99)").body, raw.suffix(3))

        let first = try await DesktopFrame.decodeRaw(asset, at: 0)
        guard case .frame(let f0) = first else { return XCTFail("Expected frame 0") }
        let second = try await DesktopFrame.decodeRaw(asset, at: f0.timeUs + f0.durationUs)
        guard case .frame(let f1) = second else { return XCTFail("Expected frame 1") }
        XCTAssertEqual(f0.width, 64)
        XCTAssertEqual(f1.bytes.count, 64 * 64 * 4)
        XCTAssertLessThan(f0.bytes[0], f1.bytes[0])
        let end = try await DesktopFrame.decodeRaw(asset, at: f1.timeUs + f1.durationUs)
        guard case .end = end else { return XCTFail("Expected end") }
    }

    private func writeProRes(_ url: URL) async throws {
        let writer = try AVAssetWriter(outputURL: url, fileType: .mov)
        let input = AVAssetWriterInput(mediaType: .video, outputSettings: [
            AVVideoCodecKey: AVVideoCodecType.proRes422, AVVideoWidthKey: 64, AVVideoHeightKey: 64,
        ])
        let adaptor = AVAssetWriterInputPixelBufferAdaptor(assetWriterInput: input, sourcePixelBufferAttributes: nil)
        writer.add(input)
        XCTAssertTrue(writer.startWriting())
        writer.startSession(atSourceTime: .zero)
        for idx in 0...1 {
            while !input.isReadyForMoreMediaData { try await Task.sleep(for: .milliseconds(2)) }
            var buf: CVPixelBuffer?
            CVPixelBufferCreate(nil, 64, 64, kCVPixelFormatType_32BGRA, nil, &buf)
            let pb = try XCTUnwrap(buf)
            CVPixelBufferLockBaseAddress(pb, [])
            memset(try XCTUnwrap(CVPixelBufferGetBaseAddress(pb)), Int32(idx == 0 ? 30 : 220), CVPixelBufferGetDataSize(pb))
            CVPixelBufferUnlockBaseAddress(pb, [])
            XCTAssertTrue(adaptor.append(pb, withPresentationTime: CMTime(value: Int64(idx), timescale: 8)))
        }
        input.markAsFinished()
        writer.endSession(atSourceTime: CMTime(value: 2, timescale: 8))
        await writer.finishWriting()
        XCTAssertEqual(writer.status, .completed)
    }
}
