import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

/// The takes of one project that wait for an owner decision, in the server's order.
package struct MediaWaiting: Sendable {
    let takes: [InboxEntry]

    /// What the project tab shows: the reviews that wait, however many items each one has.
    package var tab: (count: Int, summary: String) { (reviews, summary) }

    private var reviews: Int { Set(takes.map { $0.record["round_id"].string.opaqueID }).count }

    var summary: String {
        let items = takes.count > reviews ? ", with \(takes.count) items" : ""
        return switch reviews {
        case 0: "No review waits for your decision"
        case 1: "1 review waits for your decision\(items)"
        default: "\(reviews) reviews wait for your decision\(items)"
        }
    }

    /// Reads once more when the list changes between two of its pages.
    static func read(_ api: MediaClient) async throws -> Self {
        do { return try await pages(api) }
        catch ClientError.refused(_, "CURSOR_RESET") { return try await pages(api) }
    }

    /// The server lists every project the owner can see and has no project filter for this list.
    private static func pages(_ api: MediaClient) async throws -> Self {
        var takes: [InboxEntry] = []
        var cursor: String?
        var seen = Set<String>()
        repeat {
            try Task.checkCancellation()
            let page = try await page(api, cursor: cursor)
            takes += page.entries.filter { $0.id.project.opaqueID == api.project.opaqueID }
            cursor = page.next
            if let cursor, !seen.insert(cursor).inserted { throw ClientError.invalidResponse }
        } while cursor != nil
        return Self(takes: takes)
    }

    private static func page(_ api: MediaClient, cursor: String?) async throws -> OwnerInboxPage {
        var fields = ["surface": "requests", "owner_inbox_status": "open", "owner_inbox_kind": "media", "limit": "50"]
        fields["cursor"] = cursor
        let arguments = fields.sorted { $0.key < $1.key }.map { URLQueryItem(name: $0.key, value: $0.value) }
        let data = try await api.read(.init(["v1", "workspace"], arguments: arguments, projectID: api.project,
                                            scopeGeneration: OwnerReadNamespace.current, reusable: false)).decode(WatchValue.self)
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
    /// Off when a later count no longer has the take.
    var waits = true

    /// Why Media review cannot open a take.
    enum Obstacle {
        case round, type

        func notice(alert: Bool) -> String {
            let take = alert ? "take from this alert" : "waiting take"
            return self == .round ? "The round of the \(take) is not available."
                : "The \(take) belongs to a review type that is turned off."
        }
    }

    /// The first take whose round belongs to a type that Media review shows, and why the takes before it were skipped.
    static func first(of takes: [InboxEntry], types: [MediaRow], api: MediaClient) async throws -> (Self?, Obstacle?) {
        var skipped = Set<OpaqueID>()
        var obstacle: Obstacle?
        for take in takes {
            let round = try take.record.requiredText("round_id")
            guard skipped.insert(round.opaqueID).inserted else { continue }
            let header = try await api.roundHeader(round)?.value ?? .null
            if let state = header["state"].string.flatMap(MediaRoundState.init),
               let type = types.first(where: { $0.id.opaqueID == header["type_id"].string.opaqueID }) {
                return try (Self(type: type.id, round: MediaRow(header), state: state, item: take.id.id), obstacle)
            }
            obstacle = obstacle ?? (header == .null ? .round : .type)
        }
        return (nil, obstacle)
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
        let (location, obstacle) = try await MediaTakeLocation.first(of: takes, types: configuration.enabledTypes, api: api)
        if wanted != nil || location == nil { notice = notice ?? obstacle?.notice(alert: wanted != nil) }
        return (location, notice)
    }
}

/// Says that this visit does not use the saved filter.
struct MediaFilterNotice: View {
    let restore: () -> Void

    var body: some View {
        HStack {
            Text("Your saved filter hides the waiting take, so the list shows every item for now. The filter stays saved.")
                .foregroundStyle(.secondary)
            Button("Use saved filter", action: restore).buttonStyle(.link)
        }.checklistFont(.caption)
    }
}

struct MediaCardState: View {
    let row: MediaRow
    let selected: Bool

    var body: some View {
        HStack {
            Text(mediaTitle(row.record.text("disposition") ?? "pending"))
            if selected { Label("Selected", systemImage: "checkmark.circle.fill").foregroundStyle(Color.checklistAccentText) }
        }.checklistFont(.caption)
    }
}
