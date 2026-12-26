@testable import ChecklistTestFixtures
import Foundation
@testable import ChecklistMedia
@testable import ChecklistOwner
@testable import ChecklistTransport

/// Four types in project p. The waiting takes are in an open video round, a story draft and a retired type's round.
final class MediaTakeNetwork: @unchecked Sendable {
    enum Quirk { case refusesList, changesBetweenPages, losesVideoRound, longList, cards }
    private let quirks: Set<Quirk>
    private let seen = Record<[String]>()
    var queries: [String] { sent("/v1/workspace") }
    var rounds: [String] { sent("/v1/queries/media_round_page") }
    var items: [String] { sent("/v1/queries/media_item_get") }
    var counts: [String] { sent("/v1/queries/media_item_counts") }
    var lastFilter: WatchValue { Self.filter(sent("/v1/queries/media_item_page").last ?? "") }

    init(_ quirks: Set<Quirk> = []) { self.quirks = quirks }

    @MainActor func session(_ test: (MediaClient) async throws -> Void) async throws {
        let fixture = try OwnerFixture { [self] request, reply, _ in respond(request, reply) }
        try await fixture.withSession { _ in try await test(MediaClient(client: fixture.client, project: "p")) }
    }

    private func sent(_ path: String) -> [String] { seen.values.filter { $0[0] == path }.map { $0[1] } }

    private func respond(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        let query = request.query ?? ""
        seen.add([request.path, query])
        let type = ["retired", "video", "story"].first { query.contains("round_id=\($0)-round") || query.contains("type_id=\($0)") } ?? "image"
        switch request.path {
        case "/v1/workspace": sendTakes(reply, second: query.contains("cursor=second"))
        case "/v1/queries/media_navigation":
            OwnerFixture.respond(reply, data: ["types": ["image", "video", "story", "retired"].map { id in
                ["id": id, "title": id, "project_id": "p", "state": id == "retired" ? "retired" : "active", "enabled": id != "retired"]
            }])
        case "/v1/queries/media_round_header":
            if type == "video", quirks.contains(.losesVideoRound) { reply.json(404, ["error": ["code": "NOT_FOUND"]]) }
            else { OwnerFixture.respond(reply, data: round(type)) }
        case "/v1/queries/media_round_page":
            OwnerFixture.respond(reply, data: ["rows": [round(type)], "offset": 0, "has_more": false])
        case "/v1/queries/media_item_page", "/v1/queries/media_item_counts":
            OwnerFixture.respond(reply, data: itemPage(type, query: query))
        default: return false
        }
        return true
    }

    private func sendTakes(_ reply: LoopbackHTTPS.Reply, second: Bool) {
        if quirks.contains(.refusesList) { reply.json(400, ["error": ["code": "INVALID_INPUT"]]) }
        else if quirks.contains(.changesBetweenPages), queries.count == 2 { ActivityFrame.refuseCursor(reply) }
        else { OwnerFixture.respond(reply, data: ["owner_inbox": Self.page(second: second)]) }
    }

    private func round(_ type: String) -> [String: Any] {
        let fields = quirks.contains(.cards) ? ["character", "animation_label", "direction"] : ["direction"]
        return ["id": "\(type)-round", "project_id": "p", "type_id": type, "title": "\(type) scene",
                "state": type == "story" ? "draft" : "open",
                "type_revision": ["schema": ["layout": ["kind": quirks.contains(.cards) ? "video_compare" : "audio_compare", "loop": true], "fields": fields.map { ["id": $0] }]]]
    }

    /// Two pending items and an accepted one. A long list has one item on each page.
    private func itemPage(_ type: String, query: String) -> [String: Any] {
        let filter = Self.filter(query)
        let items = [["other", "pending"], ["approved", "accepted"], [type == "story" ? "draft-take" : "video-take", "pending"]].filter { item in
            (filter["dispositions"] == .null || filter["dispositions"].array.contains(.string(item[1]))) &&
                !filter["hidden_item_ids"].array.contains(.string(item[0]))
        }
        let start = query.contains("cursor=next") ? 1 : 0
        let more = quirks.contains(.longList) && start == 0 && items.count > 1
        let rows = more ? items.prefix(1) : items.dropFirst(start)
        return ["round_id": "\(type)-round", "has_more": more, "next_cursor": more ? "next" : NSNull(),
                "counts": Dictionary(grouping: items) { $0[1] }.mapValues(\.count),
                "rows": rows.map { ["id": $0[0], "title": $0[0], "target_id": "draft-\($0[0])", "disposition": $0[1]] }]
    }

    static func filter(_ query: String) -> WatchValue {
        let text = URLComponents(string: "?" + query)?.queryItems?.first { $0.name == "filter" }?.value ?? ""
        let plain = text.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        let data = Data(base64Encoded: plain.padding(toLength: (plain.count + 3) / 4 * 4, withPad: "=", startingAt: 0))
        return data.flatMap { try? JSONDecoder().decode(WatchValue.self, from: $0) } ?? .null
    }

    private static func page(second: Bool) -> [String: Any] {
        let rows = second ? [take("video-take", round: "video-round"), take("draft-take", round: "story-round", state: "draft")]
            : [take("other", round: "other-round", project: "q"), take("old-take", round: "retired-round")]
        return ["version": 1, "status": "open", "actionable_count": 4, "has_more": !second,
                "next_cursor": second ? NSNull() : "second", "rows": rows]
    }

    private static func take(_ id: String, round: String, project: String = "p", state: String = "open") -> [String: Any] {
        mediaEntry(id, state: state).merging(["round_id": round, "project_id": project]) { _, value in value }
    }
}
