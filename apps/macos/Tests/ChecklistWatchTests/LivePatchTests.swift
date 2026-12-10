import Foundation
import XCTest
@testable import ChecklistApp
@testable import ChecklistTransport

@MainActor
final class LivePatchTests: XCTestCase {
    func testCancellationErrorMapsToStaleNotFailed() {
        XCTAssertEqual(WatchIssue(CancellationError()), .stale)
    }

    func testResynchronizingPreservesLoadedPages() async throws {
        let titleState = Record<String>()
        titleState.add("Original")
        let fixture = try makePatchFixture(listReads: Record<String>(), t2DetailReads: Record<String>(), titleState: titleState)
        defer { fixture.server.close() }
        let model = WatchModel()
        let watch = try await fixture.start(model)
        defer { watch.cancel() }
        model.open(.ticket(.init("p", "t2")))
        try await waitForWatch { model.detail.value?.primary["id"].string == "t2" }

        model.connectionStatus(.resynchronizing)
        XCTAssertEqual(model.status, .resynchronizing)
        XCTAssertEqual(model.projects.value?.count, 3)
        XCTAssertEqual(model.tickets.value?.tasks.first?.title, "Original")
        XCTAssertEqual(model.detail.value?.primary["id"].string, "t2")
    }

    func testSingleTaskEventPatchesInPlaceAndMessageEventSkipsListReload() async throws {
        let listReads = Record<String>()
        let t2DetailReads = Record<String>()
        let titleState = Record<String>()
        titleState.add("Before")
        let fixture = try makePatchFixture(listReads: listReads, t2DetailReads: t2DetailReads, titleState: titleState)
        defer { fixture.server.close() }
        let model = WatchModel()
        let watch = try await fixture.start(model)
        defer { watch.cancel() }
        model.selectProject(.init("p", "p"))
        try await waitForWatch { model.tickets.value?.tasks.count == 2 }
        model.open(.ticket(.init("p", "t2")))
        try await waitForWatch { model.detail.value?.primary["id"].string == "t2" }

        let originalReadID = try XCTUnwrap(model.tickets.value?.readID)
        let (listBefore, detailBefore) = (listReads.values.count, t2DetailReads.values.count)
        let stream = try XCTUnwrap(fixture.streams.values.first)

        titleState.add("Patched Title")
        stream.write(
            ActivityFrame.change("e1", cursor: "c1", project: "p", entity: .init(id: "t1", kind: "task"), kind: "task_updated")
                + ActivityFrame.checkpoint("c1")
        )
        try await waitForWatch { model.tickets.value?.tasks.first?.title == "Patched Title" }
        XCTAssertEqual(model.tickets.value?.readID, originalReadID)
        XCTAssertEqual(listReads.values.count, listBefore)
        XCTAssertEqual(t2DetailReads.values.count, detailBefore)

        stream.write(
            ActivityFrame.change("e2", cursor: "c2", project: "p", entity: .init(id: "m1", kind: "message"), kind: "note_sent")
                + ActivityFrame.checkpoint("c2")
        )
        try await waitForWatch { t2DetailReads.values.count > detailBefore }
        XCTAssertEqual(listReads.values.count, listBefore)
    }

    private func makePatchFixture(
        listReads: Record<String>, t2DetailReads: Record<String>, titleState: Record<String>
    ) throws -> WatchFixture {
        try WatchFixture { request, reply, _ in
            let currentTitle = titleState.values.last ?? "Before"
            switch request.path {
            case "/v1/projects": WatchFixture.projects(reply)
            case "/v1/tickets", "/v1/projects/p/tickets":
                listReads.add(request.path)
                reply.json(WatchFixture.page(tasks: [
                    WatchFixture.record("t1", "p", "active", title: currentTitle),
                    WatchFixture.record("t2", "p", "queued", title: "Second"),
                ]))
            case "/v1/projects/p/tickets/t1":
                reply.json(["data": WatchFixture.record("t1", "p", "active", title: currentTitle)])
            case "/v1/projects/p/tickets/t2":
                t2DetailReads.add(request.path)
                reply.json(["data": WatchFixture.record("t2", "p", "queued", title: "Second")])
            case "/v1/projects/p/tickets/t2/relations":
                reply.json(["data": ["relations": []]])
            default: return false
            }
            return true
        }
    }

    func testSameScopeTokenRefreshKeepsLiveStreamWithoutRebootstrap() async throws {
        let bootstraps = Record<String>()
        let fixture = try WatchFixture { request, reply, _ in
            switch request.path {
            case "/v1/projects": WatchFixture.projects(reply)
            case "/v1/tickets":
                reply.json(WatchFixture.page(tasks: [WatchFixture.record("t1", "p", "active")]))
            default: return false
            }
            return true
        }
        defer { fixture.server.close() }
        let model = WatchModel()
        let watch = try await fixture.start(model)
        defer { watch.cancel() }
        for req in fixture.server.requests where req.path == "/v1/workspace/bootstrap" {
            bootstraps.add(req.path)
        }
        XCTAssertEqual(bootstraps.values.count, 1)

        fixture.device.permit()
        try await fixture.client.refresh()
        try await Task.sleep(for: .milliseconds(150))
        let afterBootstraps = fixture.server.requests.filter { $0.path == "/v1/workspace/bootstrap" }
        XCTAssertEqual(afterBootstraps.count, 1)
        XCTAssertEqual(model.status, .current)
        XCTAssertEqual(model.tickets.value?.tasks.first?.id.id, "t1")
    }
}
