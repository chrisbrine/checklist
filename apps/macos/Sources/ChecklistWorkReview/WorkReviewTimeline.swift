import ChecklistOwner
import ChecklistTransport
import Foundation

struct WorkReviewTimeline {
    private(set) var events: [WorkReviewRecord] = []
    private(set) var next: String?

    mutating func receive(_ page: WorkReviewPage, more: Bool) {
        if !more { events.removeAll() }
        var ids = Set(events.map(\.id))
        events += page.rows.compactMap(WorkReviewRecord.init).filter { ids.insert($0.id).inserted }
        next = page.next
    }

    var attemptEvents: [WorkReviewRecord] {
        events.filter { Self.attemptEventKinds.contains($0.raw["kind"].string ?? "") }
    }

    static let attemptEventKinds: Set<String> = [
        "work_claimed", "work_checkpoint", "work_released", "work_taken_over", "work_submitted",
        "claim_revoked", "work_released_native_closure", "work_handoff_accepted", "work_returned_from_review",
    ]

    func reviewEvents(for manifest: String) -> [WorkReviewRecord] {
        events.filter {
            $0.raw["manifest_id"].string.opaqueID == manifest.opaqueID &&
                ["review_recorded", "review_reject"].contains($0.raw["kind"].string ?? "")
        }
    }

    func manifests(current: String?, recorded: [WatchValue]) -> [OpaqueID] {
        var ids = Set<OpaqueID>()
        let history = events.reversed().compactMap { event in
            event.raw["kind"].string == "work_submitted" ? event.raw.identifier("manifest_id") : nil
        }
        return ([current].compactMap { $0 } + recorded.compactMap { $0.identifier("id") } + history)
            .map(\.opaqueID)
            .filter { ids.insert($0).inserted }
    }

    func reviewIDs(for manifest: String) -> [OpaqueID] {
        var ids = Set<OpaqueID>()
        return events.filter { $0.raw["manifest_id"].string.opaqueID == manifest.opaqueID }.flatMap {
            [$0.raw.identifier("review_request_id")].compactMap { $0 } + $0.raw["review_request_ids"].array.compactMap(\.string)
        }
        .map(\.opaqueID)
        .filter { ids.insert($0).inserted }
    }
}

struct WorkReviewer: Identifiable {
    let id: OpaqueID
    let name: String

    init?(_ value: WatchValue, ticket: WatchID) {
        guard let identifier = value.identifier("id"), value["state"].string == "active",
              value["project_id"].string.opaqueID == ticket.project.opaqueID
        else { return nil }
        id = identifier.opaqueID
        let label = value["label"].string ?? identifier
        let provider = value["provider"].string?.capitalized
        name = [label, provider].compactMap { $0 }.joined(separator: " · ")
    }
}
