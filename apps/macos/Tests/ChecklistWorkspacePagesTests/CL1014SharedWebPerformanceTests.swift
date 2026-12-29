import ChecklistTransport
import Foundation
import WebKit
import XCTest
@testable import ChecklistSharedWeb

@MainActor
final class CL1014SharedWebPerformanceTests: XCTestCase {
    func testSharedPageWebStoreReusesPerClientAndResetsCleanly() {
        final class Token {}
        let pool = SharedPage.WebStore(), a = Token(), b = Token()
        let first = pool.store(for: a)
        XCTAssertTrue(first === pool.store(for: a))
        XCTAssertFalse(first.isPersistent)
        let other = pool.store(for: b)
        XCTAssertFalse(other === first)
        pool.reset()
        XCTAssertFalse(pool.store(for: b) === other)
    }

    func testDesktopReadsKeysScopeByGrantGenerationAndSkipsRedecodingUnchangedETag() async throws {
        let project = PageProject(id: "p", name: "Proj", grantGeneration: "42")
        final class SpySurface: PageSurface {
            let title = "Spy"
            let projects: [PageProject]
            let start: [String: String] = [:]
            let capabilities: [String] = []
            let routes = [PageRoute("projects/{project}")]
            let replyFields: Set<String> = ["id", "name", "project_id"]
            let cursorNames: [String: String] = [:]
            let requests: [String: PageRequestRule] = [:]
            var deliveries = 0
            init(_ p: PageProject) { projects = [p] }
            func delivered(_ reply: PageValue, for address: PageAddress) throws { deliveries += 1 }
            func lists(_ file: PageFile) -> Bool { false }
            func classes(of change: PageChange) -> [String] { [] }
            func perform(_ request: PageRequest) async throws -> [String: String] { [:] }
            func scope(to projects: [PageProject]) {}
            func end() {}
        }
        actor Collector {
            var generations: [String?] = []
            func record(_ g: String?) { generations.append(g) }
        }
        let collector = Collector()
        let body = Data(#"{"data":{"id":"p","name":"Proj","project_id":"p"}}"#.utf8)
        let source = PageSource(fetch: { query in
            await collector.record(query.scopeGeneration)
            return (body, "\"1-tag\"")
        }, load: { _, _ in throw WatchIssue.denied })
        let s1 = SpySurface(project), s2 = SpySurface(project)
        let r1 = DesktopReads(surface: s1, rules: PageRules(s1), scope: PageScope([project]), view: "v1", source: source)
        let r2 = DesktopReads(surface: s2, rules: PageRules(s2), scope: PageScope([project]), view: "v2", source: source)
        let first = try await r1.read("/v1/projects/p1_70", validator: "")
        let etag = try XCTUnwrap(first["etag"] as? String)
        XCTAssertEqual(s1.deliveries, 1)
        let hit304 = try await r1.read("/v1/projects/p1_70", validator: etag)
        XCTAssertEqual(hit304["status"] as? Int, 304)
        XCTAssertEqual(s1.deliveries, 1, "Unchanged ETag must return 304 before re-decoding/delivering")
        _ = try await r2.read("/v1/projects/p1_70", validator: "")
        let gens = await collector.generations
        XCTAssertEqual(gens, ["42", "42", "42"])
    }

    func testDesktopFilesDeduplicatesConcurrentOpens() async throws {
        let project = PageProject(id: "p", name: "Proj"), payload = Data("abcdef".utf8)
        let surface = MediaSurface(project: project)
        let source = PageSource(fetch: { _ in
            (Data(#"{"data":{"item":{"icon":{"object_id":"pic","version":"1","sha256":"\#(payload.sha256)"}}}}"#.utf8), nil)
        }, load: { _, _ in throw WatchIssue.denied })
        let reads = DesktopReads(surface: surface, rules: PageRules(surface), scope: PageScope([project]), view: "v", source: source)
        _ = try await reads.read("/v1/projects/p1_70", validator: "")
        actor Counter { var calls = 0; func inc() { calls += 1 } }
        let counter = Counter()
        let files = DesktopFiles(reads: reads) { key, _ in
            await counter.inc()
            try await Task.sleep(for: .milliseconds(60))
            return try VerifiedAsset(key: key, version: 1, expectedSize: Int64(payload.count), bytes: payload)
        }
        let url = try XCTUnwrap(URL(string: "checklist-app://localhost/v1/web/projects/p1_70/icon/pic?object_version=1&sha256=\(payload.sha256)"))
        async let h1 = files.open(url)
        async let h2 = files.open(url)
        async let h3 = files.open(url)
        let handles = try await [h1, h2, h3]
        XCTAssertEqual(Set(handles).count, 1)
        let calls = await counter.calls
        XCTAssertEqual(calls, 1)
    }

    func testDesktopBinaryStreamsRangeOverSchemeHandlerWithoutBase64() async throws {
        let project = PageProject(id: "p", name: "Proj"), payload = Data([0, 1, 2, 3, 4, 5, 6, 7])
        let source = PageSource(fetch: { _ in
            (Data(#"{"data":{"item":{"icon":{"object_id":"pic","version":"1","sha256":"\#(payload.sha256)"}}}}"#.utf8), nil)
        }, load: { key, _ in
            try VerifiedAsset(key: key, version: 1, expectedSize: Int64(payload.count), bytes: payload)
        })
        let host = DesktopHost(bundle: WebBundle(lazyRoot: URL(fileURLWithPath: "/nonexistent")), source: source) { _ in
            MediaSurface(project: project)
        }
        _ = try await host.scheme.files.reads.read("/v1/projects/p1_70", validator: "")
        let assetURL = try XCTUnwrap(URL(string: "checklist-app://localhost/v1/web/projects/p1_70/icon/pic?object_version=1&sha256=\(payload.sha256)"))
        let handle = try await host.scheme.files.open(assetURL)
        let rangeURL = try XCTUnwrap(URL(string: "checklist-app://localhost/_desktop/range/\(handle)?offset=2&length=4"))
        let reply = try await host.binaryResponse(rangeURL, request: URLRequest(url: rangeURL))
        XCTAssertEqual(reply.status, 200)
        XCTAssertEqual(reply.headers["Content-Type"], "application/octet-stream")
        XCTAssertEqual(reply.body, Data([2, 3, 4, 5]))
        var suffixRequest = URLRequest(url: rangeURL)
        suffixRequest.setValue("bytes=-3", forHTTPHeaderField: "Range")
        let suffixReply = try await host.binaryResponse(rangeURL, request: suffixRequest)
        XCTAssertEqual(suffixReply.status, 206)
        XCTAssertEqual(suffixReply.body, Data([5, 6, 7]))
    }
}
