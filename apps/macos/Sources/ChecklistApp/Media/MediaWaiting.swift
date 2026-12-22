import ChecklistOwner
import ChecklistTransport
import SwiftUI

/// The takes of one project that wait for an owner decision, in the server's order.
package struct MediaWaiting: Sendable {
    let takes: [InboxEntry]

    /// What the project tab shows.
    package var tab: (count: Int, summary: String) { (takes.count, summary) }

    var summary: String {
        switch takes.count {
        case 0: "No take waits for your decision"
        case 1: "1 take waits for your decision"
        default: "\(takes.count) takes wait for your decision"
        }
    }

    /// The server lists every project the owner can see and has no project filter for this list.
    static func read(_ api: MediaClient) async throws -> Self {
        var takes: [InboxEntry] = []
        var cursor: String?
        var seen = Set<String>()
        repeat {
            try Task.checkCancellation()
            let page = try await page(api.client, cursor: cursor)
            takes += page.entries.filter { $0.id.project.opaqueID == api.project.opaqueID }
            cursor = page.next
            if let cursor, !seen.insert(cursor).inserted { throw ClientError.invalidResponse }
        } while cursor != nil
        return Self(takes: takes)
    }

    private static func page(_ client: ChecklistClient, cursor: String?) async throws -> OwnerInboxPage {
        var fields = ["surface": "requests", "owner_inbox_status": "open", "owner_inbox_kind": "media", "limit": "50"]
        fields["cursor"] = cursor
        let arguments = fields.sorted { $0.key < $1.key }.map { URLQueryItem(name: $0.key, value: $0.value) }
        let data = try await client.ownerRead(["v1", "workspace"], arguments: arguments)
        let page = try OwnerInboxPage(data["owner_inbox"], status: .open, isFirstPage: cursor == nil)
        guard page.entries.allSatisfy({ $0.id.kind == .media }) else { throw ClientError.invalidResponse }
        return page
    }
}

/// One click on a media alert.
package struct MediaReviewLink: Equatable, Sendable {
    let take: String
    private let activation = UUID()

    package init(take: String) { self.take = take }
}

package extension EnvironmentValues {
    @Entry var mediaReviewLink: MediaReviewLink? = nil
}

/// The type, round and item of one waiting take.
struct MediaTakeLocation: Equatable, Sendable {
    let id = UUID()
    let type: String
    let round: MediaRow
    let state: MediaRoundState
    let item: String

    /// The first take whose round belongs to a type that Media review shows.
    static func first(of takes: [InboxEntry], types: [MediaRow], api: MediaClient) async throws -> Self? {
        var skipped = Set<OpaqueID>()
        for take in takes {
            let round = try take.record.requiredText("round_id")
            guard !skipped.contains(round.opaqueID) else { continue }
            if let header = try await api.roundHeader(round)?.value,
               let state = header["state"].string.flatMap(MediaRoundState.init),
               let type = types.first(where: { $0.id.opaqueID == header["type_id"].string.opaqueID }) {
                return try Self(type: type.id, round: MediaRow(header), state: state, item: take.id.id)
            }
            skipped.insert(round.opaqueID)
        }
        return nil
    }
}

struct MediaTakeSearch: Sendable {
    let api: MediaClient
    let configuration: ProjectMediaConfiguration

    /// Finds the alert's take, or the first waiting take when `wanted` is nil.
    /// An alert can be newer than the list that the project last read.
    func find(_ wanted: String?) async throws -> (location: MediaTakeLocation?, notice: String?) {
        var takes = configuration.waiting?.takes ?? []
        var notice: String?
        if let wanted {
            func isWanted(_ take: InboxEntry) -> Bool { take.id.id.opaqueID == wanted.opaqueID }
            if !takes.contains(where: isWanted) { takes = try await MediaWaiting.read(api).takes }
            if !takes.contains(where: isWanted) { notice = "The take from this alert no longer waits for your decision." }
            takes = takes.filter(isWanted) + takes.filter { !isWanted($0) }
        }
        let location = try await MediaTakeLocation.first(of: takes, types: configuration.enabledTypes, api: api)
        if location == nil, !takes.isEmpty {
            notice = "The waiting takes belong to a review type that is turned off."
        } else if let wanted, notice == nil, location?.item.opaqueID != wanted.opaqueID {
            notice = "The take from this alert belongs to a review type that is turned off."
        }
        return (location, notice)
    }
}
