import ChecklistMedia
import ChecklistOwner
import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation

extension RoundVisit {
    func group(_ records: RoundRecords, prior: WatchValue? = nil) async throws -> RoundIntent {
        let plan = prior.map { MediaBulkPlan(operation: $0) }
        let query = try selection(records, retry: plan?.unresolved)
        guard let data = try await query.read() else { throw WatchIssue.changed }
        let fence = try MediaBulkPreview.fence(data)
        guard try MediaRoundFence(header: records.header).manifest() == fence else { throw WatchIssue.changed }
        let key = WatchID(api.project, round)
        let notes = try await MediaRoundDesk.notes(api.client, key)
        let pending = try await MediaRoundDesk.openItems(api.client, key)
        try await validate()
        if let plan, let prior {
            guard plan.retryBlocked == nil, try await lookup(prior.requiredText("id")) == prior else { throw WatchIssue.changed }
            let candidates = data["entries"].array.filter { row in
                guard let id = row["item_id"].string.opaqueID else { return false }
                return !pending.contains(id) && notes[id]?.text("note") == nil
            }
            return try retry(plan, prior: prior, data: data, candidates: candidates)
        }
        let choice = try choice()
        let shown = try MediaBulkPreview(snapshot: data, query: query, choice: choice, drafts: notes, open: pending)
        let args = try shown.arguments
        var lines = ["\(shown.items.count) selected · \(mediaTitle(form["decision"]))", form["note"]]
        lines += Self.omissionLines(shown)
        if shown.agentChanges > 0 { lines.append("\(shown.agentChanges) flagged for changes by an agent.") }
        lines += shown.rows.map(\.label)
        return .init(kind: .prepare_group, method: "media_bulk_prepare", fields: args,
                     lines: lines.filter { !$0.isEmpty }, observation: data)
    }

    static func omissionLines(_ shown: MediaBulkPreview) -> [String] {
        var lines: [String] = []
        for reason in MediaBulkOmission.allCases {
            guard let count = shown.omissions[reason], count > 0 else { continue }
            lines.append("\(count) skipped · \(reason.rawValue)")
            lines += (shown.skipped[reason] ?? []).map { "Skipped · " + $0 }
        }
        return lines
    }

    private func choice() throws -> MediaBulkChoice {
        guard let decision = MediaDisposition(rawValue: form["decision"]) else { throw ClientError.invalidRequest }
        if [MediaDisposition.excluded, .changesRequested].contains(decision) { _ = try form.required("note") }
        return .init(disposition: decision, note: form["note"], undecidedOnly: form["mode"] != "items" && form["filter"].isEmpty)
    }

    private func selection(_ records: RoundRecords, retry: [String]?) throws -> MediaBulkSelection {
        var filter: [String: WatchValue] = [:]
        var ids = retry
        if ids == nil, form["mode"] == "items" {
            ids = try form.selected("items").map(\.id)
            guard ids?.isEmpty == false else { throw ClientError.invalidRequest }
        }
        if ids == nil, form["mode"] == "group" {
            let row = try form.reference("group", kind: "items")
            guard !row.group.isEmpty else { throw ClientError.invalidRequest }
            // Server metadata filters match subsets. Bind the exact path, including missing fields.
            let disposition = form["filter"]
            let members = records.rows.filter { candidate in
                candidate.group == row.group && (disposition.isEmpty || candidate.disposition == disposition)
            }
            guard !members.isEmpty else { throw ClientError.invalidRequest }
            ids = members.map(\.id)
        }
        if !form["filter"].isEmpty { filter["dispositions"] = .array([.string(form["filter"])]) }
        return .init(api: api, round: round, list: records.list, explicit: ids, filter: .object(filter))
    }

    private func retry(_ plan: MediaBulkPlan, prior: WatchValue, data: WatchValue, candidates: [WatchValue]) throws -> RoundIntent {
        let entries = try plan.retrySelection(from: candidates)
        guard !entries.isEmpty else { throw ClientError.invalidRequest }
        let chosen = Set(entries.compactMap { $0["item_id"].string.opaqueID })
        let rows = candidates.filter { $0["item_id"].string.opaqueID.map(chosen.contains) ?? false }
        var fields = try MediaBulkPreview.fence(data)
        let action = prior["action"]
        fields["disposition"] = .string(try action.requiredText("disposition"))
        if let note = action["note"].string { fields["note"] = .string(note) }
        fields["items"] = .array(entries)
        if entries.count == plan.unresolved.count { fields["supersedes_operation_id"] = prior["id"] }
        let summary = "Retry \(entries.count) failed · " + mediaTitle(try action.requiredText("disposition"))
        let lines = [summary, action.text("note") ?? ""] + rows.compactMap { $0.text("title") }
        return .init(kind: .prepare_group, method: "media_bulk_prepare", fields: fields, lines: lines, observation: data)
    }

    private func projectOperation(_ id: String) async throws -> WatchValue {
        guard UUID(uuidString: id) != nil else { throw ClientError.invalidRequest }
        let data = try await api.query("media_bulk_get", ["operation_id": .string(id)])
        try await validate()
        guard data["id"] == .string(id), data["project_id"] == .string(api.project) else { throw WatchIssue.changed }
        return data
    }

    func lookup(_ id: String) async throws -> WatchValue {
        let data = try await projectOperation(id)
        guard data["round_id"] == .string(round) else { throw WatchIssue.changed }
        return data
    }

    // The shared draft remembers a displayed receipt. The journal owns unresolved work,
    // including a send that another window dismissed or replaced while it was in flight.
    func restoreGroups() async throws {
        let saved = try await savedOperation()
        let waiting = try await api.client.pendingMediaGroups(project: api.project)
        try await validate()
        var recovered: WatchValue?
        for id in Set(waiting).sorted() where id != saved {
            let data = try await projectOperation(id)
            guard data["round_id"] == .string(round) else { continue }
            try await reconcileReceipts(data.requireArray("chunk_results"), operationID: id)
            if recovered == nil { recovered = data }
        }
        if let saved { try await showOperation(saved, remember: false) }
        else if let recovered { try presentGroup(recovered) }
    }

    func showOperation(_ id: String, remember: Bool = true) async throws {
        let data = try await lookup(id)
        let chunks = try data.requireArray("chunk_results")
        if remember { try await rememberOperation(id) }
        try await reconcileReceipts(chunks, operationID: id)
        try presentGroup(data)
    }

    private func presentGroup(_ data: WatchValue) throws {
        let id = try data.requiredText("id")
        let chunks = try data.requireArray("chunk_results")
        let rows = records?.rows ?? []
        let names = Dictionary(uniqueKeysWithValues: rows.map { ($0.id.opaqueID, $0.label) })
        var lines = ["Group \(id)", mediaTitle(try data["action"].requiredText("disposition"))]
        if let note = data["action"].text("note") { lines.append(note) }
        for (index, chunk) in chunks.enumerated() {
            let state = mediaTitle(try chunk.requiredText("state"))
            lines.append("Part \(index + 1) of \(chunks.count) · \(state)")
            if let issue = chunk["receipt"]["error"].text("code") { lines.append(mediaTitle(issue)) }
            for item in try chunk.requireArray("items") {
                let id = try item.requiredText("item_id")
                lines.append((names[id.opaqueID] ?? id) + " · " + state)
            }
        }
        operation = data
        receipt = lines
        form["operation"] = id
    }

    private func reconcileReceipts(_ chunks: [WatchValue], operationID: String) async throws {
        let waiting = try await api.client.pendingCommandIDs(awaitingReceiptOnly: true)
        guard !waiting.isEmpty else { return }
        for chunk in chunks {
            let reserved = try chunk.requiredText("command_id")
            guard let id = waiting.first(where: { $0.opaqueID == reserved.opaqueID }) else { continue }
            let state = try chunk.requiredText("state")
            let receiptless = chunk["receipt"] == .null && (state == "uncommitted" || state == "superseded")
            try await validate()
            pending = true
            let receipt = try await api.client.recoverReservedMediaChunk(
                project: api.project, operation: operationID, chunk: chunk.requiredText("id"),
                commandID: id, retiringAbsence: receiptless)
            try await validate()
            // The operation keeps the original reservation even after a proved absence.
            // If the receipt disagrees with the operation, refresh instead of sending again.
            if receiptless {
                let remaining = try await api.client.pendingCommandIDs()
                guard receipt == nil, !remaining.contains(where: { $0.opaqueID == id.opaqueID }) else {
                    throw ClientError.outcomeUnknown(id)
                }
            } else if receipt?.terminal != true {
                throw ClientError.outcomeUnknown(id)
            }
            try await validate()
            pending = false
        }
    }

    func resume(_ shown: WatchValue, confirm: @MainActor (String, String) -> Bool) async throws -> AdminSnapshot {
        let id = try shown.requiredText("id")
        if try await api.client.pendingMediaGroups(project: api.project).contains(id) { return try await read() }
        let chunks = try MediaBulkPlan(operation: shown).unsent(in: api.project)
        guard !chunks.isEmpty, try await lookup(id) == shown else { throw WatchIssue.changed }
        guard confirm("Send \(chunks.count) remaining parts?", receipt.joined(separator: "\n")) else {
            return try snapshot(.cancelled)
        }
        var current = shown
        for chunk in chunks {
            let before = current
            do {
                try await chunk.send(using: api.client) { [self] in try await verify(chunk, in: before) }
            } catch {
                try await showOperation(id, remember: false)
                return try snapshot(.pending, "Stopped. Check the saved receipts before resuming.")
            }
            didChange = true
            try await showOperation(id, remember: false)
            guard let latest = operation else { throw WatchIssue.changed }
            current = latest
        }
        return try snapshot(.recorded)
    }

    private func verify(_ chunk: MediaReservedChunk, in data: WatchValue) async throws {
        try await validate()
        guard try await api.client.pendingCommandIDs(awaitingReceiptOnly: true).contains(chunk.commandID) == false,
              try await lookup(chunk.operationID) == data,
              let part = data["chunk_results"].array.first(where: { $0["id"] == .string(chunk.chunkID) }),
              let records else { throw WatchIssue.changed }
        let items = try part.requireArray("items")
        let ids = try items.map { try $0.requiredText("item_id") }
        let query = try selection(records, retry: ids)
        guard let check = try await query.read(), check["entries"].array.count == ids.count,
              check["context_attention"].bool == false, check["manifest_id"] == data["manifest_id"] else {
            throw WatchIssue.changed
        }
        let fence = try MediaBulkPreview.fence(check)
        guard fence.allSatisfy({ data["intent"][$0.key] == $0.value }) else { throw WatchIssue.changed }
        try await verifyItems(items, check: check)
        try await validate()
    }

    private func verifyItems(_ items: [WatchValue], check: WatchValue) async throws {
        let key = WatchID(api.project, round)
        let notes = try await MediaRoundDesk.notes(api.client, key)
        let pending = try await MediaRoundDesk.openItems(api.client, key)
        for item in items {
            let id = try item.requiredText("item_id").opaqueID
            if let changed = notes[id]?["winner_id"].string, .string(changed) != item["winner_id"] { throw WatchIssue.changed }
            guard !pending.contains(id), notes[id]?.text("note") == nil,
                  let row = check["entries"].array.first(where: { $0["item_id"] == item["item_id"] }),
                  row["expected_revision"] == item["expected_revision"], row["target_id"] == item["target_id"],
                  row["review_basis_signature"] == item["review_basis_signature"] else { throw WatchIssue.changed }
        }
        try await validate()
    }
}
