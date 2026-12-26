@testable import ChecklistTestFixtures
import SwiftUI
@_exported import ChecklistTestViews
import XCTest
@testable import ChecklistApp
@testable import ChecklistMedia
@testable import ChecklistOwner
@testable import ChecklistTransport

/// One app window on project p.
@MainActor
final class LiveWindow {
    @MainActor @Observable final class Choice { var media: OpaqueID? }
    let model = WatchModel()
    let choice = Choice()
    lazy var view = HostedView(Surface(model: model, choice: choice), size: CGSize(width: 1_100, height: 800))

    private struct Surface: View {
        let model: WatchModel
        @Bindable var choice: Choice
        var body: some View { ProjectWorkspace(watcher: model, connectionLabel: "", mediaProject: $choice.media) { _ in } }
    }
}

/// A live stream, two open video rounds and a still round. The first round has three items. Replies can be held, so that a
/// change arrives during a read. A held reply keeps the data of its request.
final class MediaLiveNetwork: @unchecked Sendable {
    /// The families of the server's event writers that change no media.
    static let otherFamilies = ["agent", "attachment", "attempt", "backup", "batch", "browser_reader", "delivery", "direction", "epic",
                                "finding", "group", "machine", "message", "object", "orchestrator", "policy", "relation", "review",
                                "session", "status", "tag", "task", "taxonomy", "ticket", "triage", "workspace"]
    let streams = Record<LoopbackHTTPS.Reply>(), decided = Record<String>(), titles = Record<String>()
    /// The last value is a path that fails now, or whose record is missing now.
    let failing = Record<String?>(), missing = Record<String?>()
    /// With a value, the first round has two more accepted items and lists one item on a page.
    let long = Record<Bool>()
    /// The last value is the number of waiting takes. -1 fails the read.
    let takes = Record<Int>()
    private let events = Record<Int>(), seen = Record<[String]>(), held = Record<@Sendable () -> Void>()
    private let holds = Record<(path: String, start: Int)?>()

    var reads: Int { sent("/v1/workspace").count }
    var items: [String] { sent("/v1/queries/media_item_get").compactMap { Self.field("item_id", $0) } }
    var lists: [String] { sent("/v1/queries/media_item_page") }
    var heldReads: Int { held.values.count }

    /// Holds every later reply to a path, after a number of free ones, until `release`.
    func hold(_ path: String, after free: Int = 0) { holds.add((path, sent(path).count + free)) }
    func release(from first: Int = 0) {
        holds.add(nil)
        held.values.dropFirst(first).forEach { $0() }
    }

    @MainActor func open(windows count: Int = 1, _ test: ([LiveWindow]) async throws -> Void) async throws {
        let fixture = try OwnerFixture { [self] request, reply, _ in respond(request, reply) }
        let client = fixture.client, service = fixture.service
        defer { fixture.server.close() }
        _ = try await client.probe()
        fixture.device.permit()
        try await client.pair(approvalID: service.approval, code: service.code, confirmedServerID: service.serverID)
        let windows = (0..<count).map { _ in LiveWindow() }, first = windows[0].model
        let peers = WatchWorkspacePeers(primary: first)
        windows.dropFirst().forEach { peers.register($0.model) }
        let watch = Task {
            try await client.watch { try await first.reconcile($0, changes: $1, generation: $2, client: client) }
                status: { await first.connectionStatus($0) }
        }
        defer { withExtendedLifetime(peers) { watch.cancel(); windows.forEach { $0.view.close() } } }
        try await windows[0].view.wait("the connection") { first.status == .current }
        for window in windows { window.model.selectProject(WatchID("p", "p")) }
        for window in windows { try await window.view.wait("the Media review tab") { window.view.isEnabled("Media review") } }
        try await test(windows)
    }

    /// Whether no request comes for a while.
    func isQuiet() async throws -> Bool {
        let before = seen.values.count
        try await Task.sleep(for: .milliseconds(150))
        return seen.values.count == before
    }

    func send(_ kind: String = "updated", family: String?, project: String? = "p") {
        let id = "event-\(events.add(0))"
        streams.values.last?.write(ActivityFrame.change(id, cursor: id, project: project, entity: .init(id: "x", kind: family), kind: kind)
            + ActivityFrame.checkpoint(id))
    }

    private func sent(_ path: String) -> [String] { seen.values.filter { $0[0] == path }.map { $0[1] } }

    private func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        let query = request.query ?? "", path = query.contains("limit=100") ? "groups" : request.path
        seen.add([path, query])
        if request.path == "/v1/events" {
            reply.stream()
            reply.write(ActivityFrame.ready("ready-\(streams.add(reply))"))
            return true
        }
        guard let data = answer(request.path, query) else { return false }
        let body = try! JSONSerialization.data(withJSONObject: ["data": data]), gone = missing.values.last == path
        let fails = data.isEmpty || failing.values.last == path
        let send: @Sendable () -> Void = {
            if gone { reply.json(404, ["error": ["code": "NOT_FOUND"]]) }
            else if fails { reply.json(503, ["error": ["code": "STORE_UNAVAILABLE"]]) }
            else { reply.send(200, bytes: body, headers: ["Content-Type": "application/json", "Cache-Control": "no-store"]) }
        }
        if let hold = holds.values.last ?? nil, hold.path == path, sent(path).count > hold.start { held.add(send) } else { send() }
        return true
    }

    private func answer(_ path: String, _ query: String) -> [String: Any]? {
        switch path {
        case "/v1/projects": return ["projects": [["id": "p", "name": "Project P", "grant_generation": "1"]]]
        case "/v1/tickets", "/v1/projects/p/tickets":
            return ["schema_version": 1, "tickets_page": [
                "tasks": [], "triages": [], "ordinary_ids": [], "matched_count": 0, "scoped_count": 1, "next_cursor": NSNull(),
                "previous_cursor": NSNull(), "has_more": false, "statuses": [], "tags": [], "epics": [], "filter_triages": [],
            ]]
        case "/v1/workspace":
            let count = takes.values.last ?? 1
            return count < 0 ? [:] : ["owner_inbox": ["version": 1, "status": "open", "actionable_count": count, "has_more": false,
                                                     "next_cursor": NSNull(), "rows": (0..<count).map(Self.take)]]
        case "/v1/queries/media_navigation":
            return ["types": ["video", "still"].map { ["id": $0, "title": $0.capitalized, "project_id": "p", "enabled": true] }]
        case "/v1/queries/media_round_header": return round(Self.field("round_id", query) ?? "")
        case "/v1/queries/media_round_page":
            let ids = Self.field("type_id", query) == "video" ? ["video-round", "second-round"] : ["still-round"]
            return ["rows": ids.map(round), "offset": 0, "has_more": false]
        case "/v1/queries/media_item_page", "/v1/queries/media_item_counts": return itemPage(query)
        default: return nil
        }
    }

    private func round(_ id: String) -> [String: Any] {
        ["id": id, "project_id": "p", "type_id": id == "still-round" ? "still" : "video", "state": "open",
         "title": id == "video-round" ? titles.values.last ?? "video scene" : id.replacingOccurrences(of: "round", with: "scene"),
         "type_revision": ["schema": ["layout": ["kind": "video_compare", "loop": true],
                                      "fields": ["character", "animation_label", "direction"].map { ["id": $0] }]]]
    }

    private static func take(_ index: Int) -> [String: Any] {
        mediaEntry(index == 0 ? "video-take" : "take-\(index)", state: "open").merging(["round_id": "video-round"]) { $1 }
    }

    private func itemPage(_ query: String) -> [String: Any] {
        let filter = MediaTakeNetwork.filter(query), round = Self.field("round_id", query) ?? "", isLong = !long.values.isEmpty
        let all = round != "video-round" ? [["elsewhere", "pending"]]
            : [["other", "pending"], ["approved", "accepted"], ["video-take", "pending"]] + (isLong ? [["a", "accepted"], ["b", "accepted"]] : [])
        let items = all.map { decided.values.contains($0[0]) ? [$0[0], "accepted"] : $0 }.filter { item in
            (filter["dispositions"] == .null || filter["dispositions"].array.contains(.string(item[1]))) &&
                !filter["hidden_item_ids"].array.contains(.string(item[0]))
        }
        let start = Self.field("cursor", query).flatMap { Int($0.dropFirst()) } ?? 0, end = isLong ? min(start + 1, items.count) : items.count
        return ["round_id": round, "has_more": end < items.count, "next_cursor": end < items.count ? "c\(end)" : NSNull(),
                "counts": Dictionary(grouping: items) { $0[1] }.mapValues(\.count),
                "rows": items[start..<end].map { ["id": $0[0], "title": $0[0], "target_id": "draft-\($0[0])", "disposition": $0[1]] }]
    }

    private static func field(_ name: String, _ query: String) -> String? {
        URLComponents(string: "?" + query)?.queryItems?.first { $0.name == name }?.value
    }
}
