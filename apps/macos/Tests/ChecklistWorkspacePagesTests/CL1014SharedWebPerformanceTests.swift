import ChecklistTransport
import Foundation
import WebKit
import XCTest
@testable import ChecklistSharedWeb

@MainActor
final class CL1014SharedWebPerformanceTests: XCTestCase {
    func testSharedPageWebStoreUsesWeakOwnerAndResetsCleanly() {
        final class Token {}
        let pool = SharedPage.WebStore()
        var firstOwner: Token? = Token()
        let first = pool.store(for: firstOwner!)
        XCTAssertTrue(first === pool.store(for: firstOwner!))
        XCTAssertFalse(first.isPersistent)
        let secondOwner = Token()
        let other = pool.store(for: secondOwner)
        XCTAssertFalse(other === first)
        firstOwner = nil
        pool.reset()
        XCTAssertFalse(pool.store(for: secondOwner) === other)
    }

    func testPageCommandsDisconnectedIgnoresNonMatchingWebView() {
        let commands = PageCommands()
        let current = WKWebView(frame: .zero), older = WKWebView(frame: .zero)
        commands.page = current
        commands.disconnected(from: older)
        XCTAssertTrue(commands.page === current)
        commands.disconnected(from: current)
        XCTAssertNil(commands.page)
    }

    func testDesktopReadsKeysScopeByGrantGenerationAndSkipsReprojectionOn304() async throws {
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
        let firstCount = await r1.projectCount
        XCTAssertEqual(firstCount, 1)
        XCTAssertEqual(s1.deliveries, 1)
        let hit304 = try await r1.read("/v1/projects/p1_70", validator: etag)
        XCTAssertEqual(hit304["status"] as? Int, 304)
        let afterCount = await r1.projectCount
        XCTAssertEqual(afterCount, 1, "Unchanged ETag must skip JSON decode and projection")
        XCTAssertEqual(s1.deliveries, 2, "304 must re-deliver cached PageValue so stateful surfaces stay synchronized")
        _ = try await r2.read("/v1/projects/p1_70", validator: "")
        let gens = await collector.generations
        XCTAssertEqual(gens, ["42", "42", "42"])
    }

    func test304PreservesMediaSurfaceDisplayedFilesAttachmentsOnTicketRevisit() async throws {
        let project = PageProject(id: "p", name: "Proj", grantGeneration: "9")
        let surface = MediaSurface(project: project)
        let shaA = String(repeating: "a", count: 64), shaB = String(repeating: "b", count: 64)
        let bodyA = Data(#"{"data":{"project_id":"p","rows":[{"id":"att-a","task_id":"t-a","project_id":"p","version":"1","sha256":"\#(shaA)"}]}}"#.utf8)
        let bodyB = Data(#"{"data":{"project_id":"p","rows":[{"id":"att-b","task_id":"t-b","project_id":"p","version":"1","sha256":"\#(shaB)"}]}}"#.utf8)
        let source = PageSource(fetch: { query in
            query.path.contains("t-a") ? (bodyA, "\"att-a-v1\"") : (bodyB, "\"att-b-v1\"")
        }, load: { _, _ in throw WatchIssue.denied })
        let reads = DesktopReads(surface: surface, rules: PageRules(surface), scope: PageScope([project]), view: "v", source: source)
        let pathA = "/v1/projects/\(project.selector)/tickets/t-a/attachments"
        let pathB = "/v1/projects/\(project.selector)/tickets/t-b/attachments"
        let fileA = PageFile(try AssetKey(try XCTUnwrap(URL(string: "checklist-app://localhost/v1/web/projects/\(project.selector)/tickets/t-a/attachments/att-a/original?object_version=1&sha256=\(shaA)")), project: project))

        let firstA = try await reads.read(pathA, validator: "")
        let etagA = try XCTUnwrap(firstA["etag"] as? String)
        XCTAssertTrue(surface.lists(fileA))
        _ = try await reads.read(pathB, validator: "")
        XCTAssertFalse(surface.lists(fileA), "Reading ticket B overwrites DisplayedFiles.attachments")
        let revisitA = try await reads.read(pathA, validator: etagA)
        XCTAssertEqual(revisitA["status"] as? Int, 304)
        let countAfter304 = await reads.projectCount
        XCTAssertEqual(countAfter304, 2, "304 revisit must skip re-decoding ticket A attachments")
        XCTAssertTrue(surface.lists(fileA), "304 revisit must restore DisplayedFiles.attachments for ticket A")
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
