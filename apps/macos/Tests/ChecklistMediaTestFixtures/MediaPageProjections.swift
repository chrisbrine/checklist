import ChecklistTestFixtures
import ChecklistTransport
import Foundation
@testable import ChecklistSharedWeb

extension MediaPageNetwork {
    /// Like the round of the card fronts in HEIR-1137.
    package static func stillRound(_ state: String, isVideo: Bool) -> [String: Any] {
        ["id": "round", "project_id": "p", "type_id": "video", "title": "Pick a look", "state": state, "revision": 2,
         "observed_context_token": "context", "attention": [[String: Any]](), "manifest": ["id": "manifest", "digest": fixtureDigest],
         "type_revision": ["schema": [
            "layout": ["kind": isVideo ? "video_compare" : "image_compare", "review_in_draft": true, "primary_slot_id": "front", "reference_slot_ids": ["approved"]],
            "slots": [["id": "front", "label": "Card front", "kind": "image"], ["id": "approved", "label": "Approved image", "kind": "image"]],
            "fields": [["id": "card"]],
         ]]]
    }

    static func selection(_ index: Int, revision: Int = 3, waiting: Int = 1, sent: Bool = false) throws -> StripSelection {
        let name = "item-\(index)", target = "target-\(index)"
        var media = DisplayedMedia()
        let header = ["id": "round", "project_id": "p", "state": "open", "revision": "2", "waiting_count": String(waiting), "item_count": String(max(1, waiting))]
        let result = ["unsent": sent ? "0" : "1", "without_ticket": "0"]
        let query = ProjectionQuery(["v1", "owner", "web", "v1", "projects", "p1_70", "media", "rounds", "round"], projectID: "p")
        if sent {
            let next = try wire(["project_id": "p", "rows": [
                ["id": "next", "project_id": "p", "type_retired": false, "waiting_count": "1", "state": "open", "title": "Foxglove meadow"] as [String: Any],
            ]])
            let list = ProjectionQuery(Array(query.path.dropLast()), arguments: [.init(name: "state", value: "live")], projectID: "p")
            try media.record(next, for: list, kind: .rounds)
        }
        try media.record(wire(["item": ["summary": header, "result": result]]), for: query, kind: .header)
        let row = ["id": name, "target_id": target, "round_id": "round", "revision": String(revision)]
        let page = try wire(["project_id": "p", "parent_id": "round", "rows": [row], "counts": ["accepted": waiting == 0 ? "1" : "0"]])
        try media.record(page, for: .init(query.path + ["items"], projectID: "p"), kind: .items)
        return try StripSelection(["round": "round", "item": name, "target": target, "revision": String(revision)], media: media, project: "p")
    }
}

extension StripSession {
    /// What a page does that shows a take: it proposes the take, and says that it is on the screen.
    func display(_ next: StripSelection, client: ChecklistClient) {
        _ = see(["round": next.round, "item": next.item, "target": next.target, "state": "shown", "next": "", "heard": String(inputs)])
        propose(next, client: client)
    }
}
