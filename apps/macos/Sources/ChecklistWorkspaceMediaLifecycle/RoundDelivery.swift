import ChecklistMedia
import ChecklistTransport
import Foundation

/// The server routes a withdrawal to the ticket that received the decision,
/// even after every current link has been removed.
private struct SentDecision {
    let ticket: String
    let decision: WatchValue

    func verifyChange(to current: WatchValue) throws {
        for field in ["disposition", "note", "winner_id", "review_basis_signature"] {
            if (current[field].string ?? "").utf8.elementsEqual((decision[field].string ?? "").utf8) == false { return }
        }
        if (current["none_fit"].bool == true) != (decision["none_fit"].bool == true) { return }
        // History omits no_follow_up_reason. A replacement with otherwise identical
        // fields cannot prove whether this ticket will receive a message.
        throw WatchIssue.changed
    }
}

extension RoundVisit {
    func deliveryIntent(_ records: RoundRecords) async throws -> RoundIntent {
        let previous = try await sentDecisions(records.header)
        var routes: [OpaqueID: [String]] = [:]
        for row in records.rows {
            let old = previous[row.id.opaqueID]
            if let task = try await destination(row, fallback: records.header, previous: old) {
                let label = row.disposition == "pending" ? "Decision withdrawn" : mediaTitle(row.disposition)
                routes[task.opaqueID, default: []].append(row.label + " · " + label)
            }
        }
        guard !routes.isEmpty else { throw ClientError.invalidRequest }
        var lines: [String] = []
        let recipients = routes.keys.sorted { $0.rawValue.utf8.lexicographicallyPrecedes($1.rawValue.utf8) }
        for id in recipients {
            let ticket = try await api.client.ownerRead(["v1", "projects", api.project, "tickets", id.rawValue], project: api.project)
            try await validate()
            let row = ticket["task"].fields.isEmpty ? ticket : ticket["task"]
            guard row["id"].string.opaqueID == id, row["project_id"] == .string(api.project),
                  row["purged"].bool != true else { throw WatchIssue.changed }
            lines.append("Send to " + (try row.requiredText("key")))
            lines += routes[id] ?? []
        }
        return try .init(kind: .send_result, method: "media_round_send_result",
                         fields: MediaRoundFence(header: records.header).revision(),
                         lines: lines, observation: .array(recipients.map { .string($0.rawValue) }))
    }

    private func destination(_ row: MediaRow, fallback: WatchValue, previous: SentDecision?) async throws -> String? {
        guard let id = row.record.text("decision_id"), row.disposition != "stale" else { return nil }
        if row.disposition == "pending" {
            guard let previous else { return nil }
            let decision = try await currentDecision(row, id: id)
            guard decision["disposition"].string == "withdrawn" else { throw WatchIssue.changed }
            return previous.ticket
        }
        guard let task = row.record.text("task_id") ?? fallback.text("task_id") else { return nil }
        if let previous, previous.ticket.opaqueID == task.opaqueID {
            if previous.decision["id"] == .string(id) { return nil }
            let current = try await currentDecision(row, id: id)
            try previous.verifyChange(to: current)
        }
        return task
    }

    private func currentDecision(_ row: MediaRow, id: String) async throws -> WatchValue {
        let item = try await api.exact(.item(round: round, id: row.id))
        try await validate()
        let decision = item["decision"]
        guard item["published"].bool == true, item["revision"] == row.record["revision"],
              item["target"]["id"] == row.record["target_id"], decision["id"] == .string(id),
              decision["item_id"] == .string(row.id), decision["round_id"] == .string(round),
              decision["project_id"] == .string(api.project),
              try decision.requiredText("review_basis_signature") == item["target"].requiredText("review_basis_signature")
        else { throw WatchIssue.changed }
        return decision
    }

    private func sentDecisions(_ header: WatchValue) async throws -> [OpaqueID: SentDecision] {
        var remaining = try destinations(header)
        var result: [OpaqueID: SentDecision] = [:]
        var args: [String: WatchValue] = ["round_id": .string(round), "limit": .integer(100)]
        var seen = Set<OpaqueID>()
        while !remaining.isEmpty {
            let page = try await api.query("media_decision_list", args)
            try await validate()
            guard page["round_id"] == .string(round) else { throw WatchIssue.changed }
            for decision in try page.requireArray("decisions") {
                let id = try decision.requiredText("id")
                guard let ticket = remaining.removeValue(forKey: id.opaqueID) else { continue }
                let item = try decision.requiredText("item_id").opaqueID
                guard decision["project_id"] == .string(api.project), decision["round_id"] == .string(round),
                      result[item] == nil else { throw WatchIssue.changed }
                result[item] = SentDecision(ticket: ticket, decision: decision)
            }
            if remaining.isEmpty { break }
            guard page["has_more"].bool == true, let cursor = page.text("next_cursor"),
                  seen.insert(cursor.opaqueID).inserted else { throw WatchIssue.changed }
            args["cursor"] = .string(cursor)
        }
        return result
    }

    private func destinations(_ header: WatchValue) throws -> [OpaqueID: String] {
        let receipt = header["last_result_sent"]
        guard receipt != .null else { return [:] }
        let legacy = WatchValue.object(["task_id": header["task_id"], "decision_ids": receipt["decision_ids"]])
        let sends = try receipt["sends"] == .null ? [legacy] : receipt.requireArray("sends")
        var destinations: [OpaqueID: String] = [:]
        for send in sends {
            let task = try send.requiredText("task_id")
            for value in try send.requireArray("decision_ids") {
                guard let id = value.string, !id.isEmpty, destinations[id.opaqueID] == nil else { throw WatchIssue.changed }
                destinations[id.opaqueID] = task
            }
        }
        return destinations
    }
}
