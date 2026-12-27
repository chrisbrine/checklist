import ChecklistSharedWeb
import Foundation

struct OverviewDeliveredBatch {
    enum DigestEvent { case initial(DigestPageInput, working: Set<SummaryScopedKey>), focused(DigestPageInput, cursor: String?) }
    var tickets = Set<SummaryScopedKey>()
    var projects = Set<PageID>()
    var requests = Set<SummaryRequestKey>()
    var digest: DigestEvent?
}

/// Pure reply validation for `OverviewSurface.delivered(_:for:)`.
/// Refuses the entire reply on any foreign row, duplicate key, count mismatch, or denied-slice leak.
enum OverviewValidation {
    private struct ValidatedGroup {
        let keys: [SummaryScopedKey]
        let tickets: [SummaryScopedKey]
        let total: UInt64
        let nextCursor: String?

        var digest: DigestPageInput { .init(rows: keys, total: total, next: nextCursor) }
    }

    static func validateOverview(_ reply: PageValue, address: PageAddress, allowed: Set<PageID>) throws -> OverviewDeliveredBatch {
        guard reply["schema_version"].number == 1, reply["workspace_version"].number == 1,
              let surface = address.query["surface"], reply["surface"].text == surface else { throw PageRefusal() }
        let scoped = address.project.map { Set([$0]) } ?? allowed
        guard scoped.isSubset(of: allowed) else { throw PageRefusal() }
        return surface == "overview"
            ? try validateCombined(reply, allowed: scoped)
            : try validateFocused(reply, surface: surface, address: address, allowed: scoped)
    }

    static func validateSummary(_ reply: PageValue, address: PageAddress, allowed: Set<PageID>) throws -> OverviewDeliveredBatch {
        guard reply["schema_version"].number == 1 else { throw PageRefusal() }
        let scoped = address.project.map { Set([$0]) } ?? allowed, page = reply["tickets_page"]
        guard scoped.isSubset(of: allowed), let ticketsOK = page["tickets_available"].flag,
              let requestsOK = page["requests_available"].flag, ticketsOK || requestsOK else { throw PageRefusal() }
        return OverviewDeliveredBatch(
            tickets: try validateSummaryTickets(page, available: ticketsOK, allowed: scoped),
            requests: try validateSummaryRequests(page, available: requestsOK, allowed: scoped)
        )
    }

    static func validateRequestPreview(_ reply: PageValue, address: PageAddress, allowed: Set<PageID>) throws -> OverviewDeliveredBatch {
        guard reply["schema_version"].number == 1, address.path.count == 4,
              let project = address.project, allowed.contains(project) else { throw PageRefusal() }
        let expectedID = PageID(address.path[3]), summary = reply["item"]["summary"]
        guard summary["project_id"].id == project, summary["id"].id == expectedID,
              let kind = summary["kind"].text, SummaryReads.requestKinds.contains(kind) else { throw PageRefusal() }
        return OverviewDeliveredBatch(requests: [.init(project: project, kind: kind, id: expectedID)])
    }

    private static func validateCombined(_ reply: PageValue, allowed: Set<PageID>) throws -> OverviewDeliveredBatch {
        let groups = reply["groups"]
        guard groups.names.isSubset(of: SummaryReads.groupOrder) else { throw PageRefusal() }
        var parsed: [String: ValidatedGroup] = [:]
        for name in SummaryReads.groupOrder {
            let group = groups[name]
            if group.names.isEmpty { continue }
            if group["available"].flag == false { try requireEmptyDeniedGroup(group); continue }
            let validated = try validateGroup(group, name: name, cap: SummaryReads.previewCap(for: name), allowed: allowed)
            parsed[name] = validated
        }
        let working = workingPreviewKeys(from: parsed)
        var batch = OverviewDeliveredBatch(tickets: working)
        if let counts = parsed["project_counts"] { batch.projects = Set(counts.keys.prefix(5).map(\.project)) }
        if let done = parsed["completed_since"] { batch.digest = .initial(done.digest, working: working) }
        // The page renders three unique completions, then three remaining results.
        for name in ["completed_since", "recent_reviews"] {
            var remaining = 3
            for ticket in parsed[name]?.tickets ?? [] where batch.tickets.insert(ticket).inserted {
                remaining -= 1
                if remaining == 0 { break }
            }
        }
        return batch
    }

    private static func validateFocused(
        _ reply: PageValue, surface: String, address: PageAddress, allowed: Set<PageID>
    ) throws -> OverviewDeliveredBatch {
        guard reply["available"].flag != false else { throw PageRefusal() }
        let validated = try validateGroup(reply, name: surface, cap: 50, allowed: allowed)
        var batch = OverviewDeliveredBatch(tickets: Set(validated.tickets))
        if surface == "project_counts" { batch.projects = Set(validated.keys.map(\.project)) }
        if surface == "completed_since" {
            batch.digest = .focused(validated.digest, cursor: address.query["cursor"])
        }
        return batch
    }

    private static func requireEmptyDeniedGroup(_ group: PageValue) throws {
        guard group["rows"].rows.isEmpty, group["total"].text == nil, group["has_more"].flag != true,
              group["next_cursor"].text == nil, group["previous_cursor"].text == nil else { throw PageRefusal() }
    }

    private static func validateGroup(_ group: PageValue, name: String, cap: Int, allowed: Set<PageID>) throws -> ValidatedGroup {
        let rows = group["rows"].rows, nextCursor = group["next_cursor"].text
        guard group.names.contains("rows"), let total = SummaryReads.parseDecimal(group["total"].text), rows.count <= cap,
              total >= UInt64(rows.count), let hasMore = group["has_more"].flag,
              hasMore == (nextCursor != nil) else { throw PageRefusal() }
        var seen = Set<SummaryScopedKey>(), ordered: [SummaryScopedKey] = [], tickets: [SummaryScopedKey] = []
        for row in rows {
            let (rowKey, ticketKey) = try validateGroupRow(row, name: name, allowed: allowed)
            guard seen.insert(rowKey).inserted else { throw PageRefusal() }
            ordered.append(rowKey)
            if let ticketKey { tickets.append(ticketKey) }
        }
        return ValidatedGroup(keys: ordered, tickets: tickets, total: total, nextCursor: nextCursor)
    }

    private static func validateGroupRow(_ row: PageValue, name: String, allowed: Set<PageID>) throws -> (SummaryScopedKey, SummaryScopedKey?) {
        guard let project = row["project_id"].id, allowed.contains(project), let id = row["id"].id else { throw PageRefusal() }
        let key = SummaryScopedKey(project: project, id: id)
        if name == "project_counts" {
            guard id == project, SummaryReads.parseDecimal(row["ticket_count"].text) != nil else { throw PageRefusal() }
            return (key, nil)
        }
        if name == "recent_reviews" {
            guard let task = row["task_id"].id else { throw PageRefusal() }
            return (key, SummaryScopedKey(project: project, id: task))
        }
        return (key, key)
    }

    private static func validateSummaryTickets(_ page: PageValue, available: Bool, allowed: Set<PageID>) throws -> Set<SummaryScopedKey> {
        let tasks = page["tasks"].rows
        if !available { try requireEmptyDeniedTickets(page, tasks: tasks); return [] }
        guard let matched = SummaryReads.parseDecimal(page["matched_count"].text), tasks.count <= 50,
              matched >= UInt64(tasks.count), page["has_more"].flag == (page["next_cursor"].text != nil) else { throw PageRefusal() }
        var tickets = Set<SummaryScopedKey>()
        for row in tasks {
            let key = try validateTicketRow(row, allowed: allowed)
            guard tickets.insert(key).inserted else { throw PageRefusal() }
        }
        return tickets
    }

    private static func requireEmptyDeniedTickets(_ page: PageValue, tasks: [PageValue]) throws {
        let count = page["matched_count"].text
        let emptyCount = count == nil || count == "" || count == "0"
        guard tasks.isEmpty, emptyCount, page["has_more"].flag != true,
              page["next_cursor"].text == nil, page["previous_cursor"].text == nil else { throw PageRefusal() }
    }

    private static func validateTicketRow(_ row: PageValue, allowed: Set<PageID>) throws -> SummaryScopedKey {
        guard let project = row["project_id"].id, allowed.contains(project), let id = row["id"].id else { throw PageRefusal() }
        return SummaryScopedKey(project: project, id: id)
    }

    private static func validateSummaryRequests(_ page: PageValue, available: Bool, allowed: Set<PageID>) throws -> Set<SummaryRequestKey> {
        let rows = page["overview_requests"].rows
        if !available { try requireEmptyDeniedRequests(page, rows: rows); return [] }
        guard let count = SummaryReads.parseDecimal(page["overview_request_count"].text),
              rows.count <= 50, count >= UInt64(rows.count) else { throw PageRefusal() }
        var seen = Set<SummaryScopedKey>(), requests = Set<SummaryRequestKey>()
        for (index, row) in rows.enumerated() {
            let req = try validateRequestRow(row, allowed: allowed)
            guard seen.insert(.init(project: req.project, id: req.id)).inserted else { throw PageRefusal() }
            if index < 3 { requests.insert(req) }
        }
        return requests
    }

    private static func requireEmptyDeniedRequests(_ page: PageValue, rows: [PageValue]) throws {
        let count = page["overview_request_count"].text
        let emptyCount = count == nil || count == "" || count == "0"
        guard rows.isEmpty, emptyCount,
              page["overview_snoozed_count"].text == nil, page["overview_actionable_count"].text == nil else { throw PageRefusal() }
    }

    private static func validateRequestRow(_ row: PageValue, allowed: Set<PageID>) throws -> SummaryRequestKey {
        guard let project = row["project_id"].id, allowed.contains(project), let id = row["id"].id,
              let kind = row["kind"].text, SummaryReads.requestKinds.contains(kind),
              let title = row["title"].text, !title.isEmpty else { throw PageRefusal() }
        return SummaryRequestKey(project: project, kind: kind, id: id)
    }

    private static func workingPreviewKeys(from groups: [String: ValidatedGroup]) -> Set<SummaryScopedKey> {
        var seen = Set<SummaryScopedKey>(), ordered: [(group: String, key: SummaryScopedKey)] = []
        for group in SummaryReads.workGroups {
            for key in groups[group]?.keys ?? [] where seen.insert(key).inserted { ordered.append((group, key)) }
        }
        var preview = Array(ordered.prefix(3))
        if let active = ordered.first(where: { $0.group == "needs_active" }),
           !preview.contains(where: { $0.key == active.key }), preview.count == 3 { preview[2] = active }
        return Set(preview.map(\.key))
    }
}
