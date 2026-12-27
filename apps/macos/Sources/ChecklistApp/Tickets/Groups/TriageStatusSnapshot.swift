import ChecklistOwner
import ChecklistTransport
import ChecklistWatchCore
import Foundation

package struct TriageStatusChoice: Identifiable, Sendable {
    package let id: OpaqueID
    package let name: String
    package let category: String

    package init?(_ row: WatchValue) {
        guard let id = row.text("id"), let name = row.text("name"), let category = row.text("category"),
              !["active", "review"].contains(category), row["retired"].bool != true else { return nil }
        self.id = id.opaqueID
        self.name = name
        self.category = category
    }

    package var requiresDirection: Bool { category == "done" }
}

package struct TriageStatusSnapshot: Sendable {
    package static let commandMemberLimit = 1000

    package let triage: GroupRecord
    package let tickets: [GroupTicket]

    package init(triage: GroupRecord, tickets: [GroupTicket]) throws {
        let ids = try triage.memberIDs()
        let suppliedIDs = Set(tickets.map { $0.id.id.opaqueID })
        guard triage.kind == .triage, !triage.archived, ids == suppliedIDs, ids.count == tickets.count,
              tickets.allSatisfy({ $0.id.project.opaqueID == triage.id.project.opaqueID })
        else { throw ClientError.stale }
        self.triage = triage
        self.tickets = tickets
    }

    package func command(
        to status: TriageStatusChoice, reason: String, directions: [String: WatchValue] = [:]
    ) throws -> GroupCommand {
        let trimmedReason = reason.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmedReason.utf8.count <= 4000 else { throw ClientError.invalidRequest }
        guard tickets.count <= Self.commandMemberLimit else { throw GroupOperationError.tooManyMembers }
        var revisions: [String: WatchValue] = [:]
        for ticket in tickets {
            guard revisions.updateValue(.integer(ticket.revision), forKey: ticket.id.id) == nil else {
                throw ClientError.invalidResponse
            }
        }
        var fields: [String: WatchValue] = [
            "target_status_id": .string(status.id.rawValue),
            "expected_member_revisions": .object(revisions),
        ]
        if !trimmedReason.isEmpty { fields["reason"] = .string(trimmedReason) }
        if status.requiresDirection && !tickets.isEmpty {
            try checkDirections(directions, comparedWith: revisions)
            fields["expected_direction_cursors"] = .object(directions)
        }
        return .bound(triage, method: "triage_transition", fields: fields)
    }

    private func checkDirections(_ directions: [String: WatchValue], comparedWith revisions: [String: WatchValue]) throws {
        guard Set(directions.keys.map(\.opaqueID)) == Set(revisions.keys.map(\.opaqueID)),
              directions.values.allSatisfy({ $0.string?.isEmpty == false })
        else { throw GroupOperationError.directionCursorsUnavailable }
    }
}

extension GroupGateway {
    package func statusChoices() async throws -> [TriageStatusChoice] {
        let result = try await read("taxonomy")
        return try result.requireArray("statuses").compactMap(TriageStatusChoice.init)
    }

    package func memberSummaries(of triage: GroupRecord) async throws -> [GroupTicket] {
        let ordered = try triage.orderedMemberIDs()
        var needed = Set(ordered)
        var tickets: [GroupTicket] = []
        for surface in [WatchTicketSurface.current, .closed, .trash] where !needed.isEmpty {
            let rows = try await memberSummaries(triage.id.id, on: surface, matching: needed)
            needed.subtract(rows.map { $0.id.id.opaqueID })
            tickets.append(contentsOf: rows)
        }
        guard needed.isEmpty else { throw ClientError.stale }
        let rows = Dictionary(uniqueKeysWithValues: tickets.map { ($0.id.id.opaqueID, $0) })
        return ordered.compactMap { rows[$0] }
    }

    private func memberSummaries(
        _ id: String, on surface: WatchTicketSurface, matching needed: Set<OpaqueID>
    ) async throws -> [GroupTicket] {
        var query = WatchQuery(project: project)
        query.triage = id
        query.surface = surface
        var cursor: String?
        var visited: Set<OpaqueID> = []
        var matched: [OpaqueID: GroupTicket] = [:]
        repeat {
            try Task.checkCancellation()
            let page = try await ticketPage(query, cursor: cursor)
            try collect(page.tasks, matching: needed, in: &matched)
            cursor = page.next
            if let token = cursor, !visited.insert(token.opaqueID).inserted { throw ClientError.invalidResponse }
        } while cursor != nil && matched.count != needed.count
        return Array(matched.values)
    }

    private func collect(
        _ rows: [WatchRow], matching expected: Set<OpaqueID>, in members: inout [OpaqueID: GroupTicket]
    ) throws {
        for row in rows where expected.contains(row.id.id.opaqueID) {
            guard members[row.id.id.opaqueID] == nil else { throw ClientError.stale }
            members[row.id.id.opaqueID] = try GroupTicket(row)
        }
    }
}
