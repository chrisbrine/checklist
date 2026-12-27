import ChecklistMedia
import ChecklistTransport
import Foundation

enum RoundEffect: String, Sendable {
    case approve_context, approve_direction, keep_context, migrate_context
    case prepare_group, create_rework, create_successor, link_ticket, clear_link
    case send_result, close_round, cancel_round, delete_round, archive_round

    var title: String { mediaTitle(rawValue) }
}

struct RoundIntent: Equatable, Sendable {
    let kind: RoundEffect
    let method: String
    let fields: [String: WatchValue]
    let lines: [String]
    var observation: WatchValue = .null
}

extension RoundVisit {
    func intent(_ kind: RoundEffect, _ records: RoundRecords) async throws -> RoundIntent {
        switch kind {
        case .prepare_group: return try await group(records, prior: operation)
        case .create_rework: return try await rework(records)
        case .create_successor: return try successor(records)
        case .link_ticket, .clear_link: return try await link(kind, records)
        case .approve_context, .approve_direction, .keep_context, .migrate_context: return try context(kind, records)
        default: return try finish(kind, records)
        }
    }

    private func finish(_ kind: RoundEffect, _ records: RoundRecords) throws -> RoundIntent {
        var args = try MediaRoundFence(header: records.header).revision()
        switch kind {
        case .close_round:
            guard let closure = records.closure, !closure.isBlocked, !records.attention else { throw WatchIssue.changed }
            return .init(kind: kind, method: "media_round_finish", fields: closure.fields, lines: ["All closure checks passed."])
        case .send_result:
            try records.verifyLinks(project: api.project)
            return .init(kind: kind, method: "media_round_send_result", fields: args, lines: records.links)
        case .archive_round:
            return .init(kind: kind, method: "media_round_archive", fields: args, lines: ["The round remains in history."])
        case .cancel_round, .delete_round:
            let deleting = kind == .delete_round, reason = try form.required("reason")
            guard reason.unicodeScalars.count <= 4000 else { throw ClientError.invalidRequest }
            args["reason"] = .string(reason)
            let effect = deleting ? "Delete this round and its eligible files. This cannot be undone." : "Stop review for this round."
            return .init(kind: kind, method: deleting ? "media_round_delete" : "media_round_cancel",
                         fields: args, lines: [effect, reason])
        default: throw ClientError.invalidRequest
        }
    }

    private func context(_ kind: RoundEffect, _ records: RoundRecords) throws -> RoundIntent {
        let header = records.header
        let approve = "media_context_approve"
        if kind == .approve_direction {
            let text = try form.required("direction")
            return .init(kind: kind, method: approve, fields: ["kind": .string("direction"),
                         "round_id": .string(round), "body": .string(text)], lines: [text])
        }
        let token = try header.requiredText("observed_context_token")
        if kind == .approve_context {
            let target = header["project_context_approval"]
            let digest = try target.requiredText("sha256")
            guard target["project_id"].string.opaqueID == api.project.opaqueID,
                  digest.utf8.count == 64, digest.allSatisfy(\.isHexDigit) else { throw WatchIssue.changed }
            let fields: [String: WatchValue] = [
                "kind": .string("project"), "context_id": .string(try target.requiredText("id")),
                "context_sha256": .string(digest), "expected_project_revision": .integer(try target.requiredRevision("project_revision")),
                "round_id": .string(round), "expected_round_revision": .integer(try header.requiredRevision()),
                "observed_context_token": .string(token),
            ]
            return .init(kind: kind, method: approve, fields: fields, lines: [try target.requiredText("body")])
        }
        let attention = try header.requireArray("attention").map { try $0.requiredText("id") }
        guard !attention.isEmpty, Set(attention.map(\.opaqueID)).count == attention.count,
              Set(header["attention_ids"].array.compactMap { $0.string.opaqueID }) == Set(attention.map(\.opaqueID))
        else { throw WatchIssue.changed }
        var fields = try MediaRoundFence(header: header).revision()
        let reason = try form.required("context_reason")
        fields["action"] = .string(kind == .keep_context ? "keep" : "migrate")
        fields["observed_context_token"] = .string(token)
        fields["attention_ids"] = .array(attention.map(WatchValue.string))
        fields["reason"] = .string(reason)
        return .init(kind: kind, method: "media_context_reconcile", fields: fields, lines: records.context + [reason])
    }

    private func link(_ kind: RoundEffect, _ records: RoundRecords) async throws -> RoundIntent {
        let ticket = kind == .link_ticket ? try form.reference("ticket", kind: "tickets") : nil
        var lines = [ticket?.label ?? "Remove the ticket link"]
        var target = MediaLinkTarget.round(records.header)
        if !form["item"].isEmpty {
            let row = try form.reference("item", kind: "items")
            let item = try await api.exact(.item(round: round, id: row.id))
            guard try item.requiredRevision() == row.record.requiredRevision(),
                  item["target"]["id"] == row.record["target_id"] else { throw WatchIssue.changed }
            target = .item(item)
            lines.append(row.label)
        }
        let command = try target.command(ticket: ticket?.id)
        return .init(kind: kind, method: command.method, fields: command.fields, lines: lines)
    }

    private func successor(_ records: RoundRecords) throws -> RoundIntent {
        let selected = try form.selected("successors"), carry = try form.selected("carry")
        guard !selected.isEmpty else { throw ClientError.invalidRequest }
        var fields = try MediaRoundFence(header: records.header).manifest(idKey: "source_round_id")
        let title = try form.required("title")
        fields["title"] = .string(title)
        var lines = [title]
        fields["items"] = .array(selected.map { row in
            var item: [String: WatchValue] = ["item_id": .string(row.id)]
            let included = carry.contains(row)
            if included { item["carry_decision_id"] = row.record["decision_id"] }
            lines.append(row.label + (included ? " · Carry " + mediaTitle(row.disposition) : ""))
            return .object(item)
        })
        return .init(kind: .create_successor, method: "media_round_successor", fields: fields, lines: lines)
    }

    func rework(_ records: RoundRecords) async throws -> RoundIntent {
        let rows = try form.selected("rework")
        let epic = try form.reference("epic", kind: "epics")
        guard !rows.isEmpty, records.epics.contains(epic) else { throw ClientError.invalidRequest }
        let data = try await api.query("media_rework_preview", [
            "round_id": .string(round), "epic_id": .string(epic.id),
            "items": .array(rows.map { .object(["item_id": .string($0.id)]) }),
        ])
        let fields = try MediaRoundFence(header: records.header).manifest()
        guard fields.allSatisfy({ data[$0.key] == $0.value }), data["epic_id"] == .string(epic.id) else { throw WatchIssue.changed }
        return try reworkIntent(data, rows: rows, epic: epic, fence: fields)
    }

    private func reworkIntent(_ data: WatchValue, rows: [MediaRow], epic: MediaRow,
                              fence: [String: WatchValue]) throws -> RoundIntent {
        var fields = fence
        var remaining = Dictionary(uniqueKeysWithValues: rows.map { ($0.id.opaqueID, $0) })
        var lines = [epic.label]
        fields["items"] = .array(try data.requireArray("items").map { item in
            guard let row = try remaining.removeValue(forKey: item.requiredText("item_id").opaqueID), row.reworkable,
                  item["decision_id"] == row.record["decision_id"], item["expected_revision"] == row.record["revision"],
                  item["target_id"] == row.record["target_id"] else { throw WatchIssue.changed }
            let label = try item.requiredText("action")
            guard ["reuse", "create"].contains(label) else { throw WatchIssue.changed }
            let outcome = label == "reuse" ? "Reuse " + (try item.requiredText("task_id")) : "New draft"
            lines.append(row.title + " · " + outcome)
            return .object(item.ownerFields(["item_id", "decision_id", "expected_revision"]))
        })
        guard remaining.isEmpty else { throw WatchIssue.changed }
        fields["epic_id"] = .string(epic.id)
        fields["preview_digest"] = .string(try data.requiredText("preview_digest"))
        return .init(kind: .create_rework, method: "media_rework_create", fields: fields, lines: lines, observation: data)
    }
}
