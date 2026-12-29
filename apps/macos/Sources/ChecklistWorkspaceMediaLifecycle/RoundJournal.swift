import ChecklistMedia
import ChecklistOwner
import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation

extension RoundVisit {
    private func key(_ purpose: String) -> DraftScope {
        .init(projectID: api.project, form: "media-management:\(purpose):\(round)")
    }

    private var commandJournal: AdminJournal<RoundEffect> {
        AdminJournal(raw: api.client, scope: key("command"))
    }

    private func draftJournal(_ purpose: String) -> AdminJournal<Data> {
        AdminJournal(bytes: api.client, scope: key(purpose))
    }

    private func store(_ value: Data?, purpose: String) async throws {
        try await validate()
        guard let scope else { throw ClientError.stale }
        try await draftJournal(purpose).storeDraft(value, in: scope)
    }

    func loadNotes() async throws -> [String: String] {
        guard let data = try await draftJournal("text").readDraft() else { return [:] }
        return try JSONDecoder().decode([String: String].self, from: data)
    }

    func saveNotes() async throws {
        let text = form.values.filter { RoundForm.textFields.contains($0.key) && !$0.value.isEmpty }
        try await store(text.isEmpty ? nil : JSONEncoder().encode(text), purpose: "text")
    }

    func savedOperation() async throws -> String? {
        try await draftJournal("group").readDraft().map { String(decoding: $0, as: UTF8.self) }
    }

    func rememberOperation(_ id: String) async throws {
        if try await savedOperation() != id { try await store(Data(id.utf8), purpose: "group") }
    }

    func dismissGroup(_ id: String) async throws {
        try await validate()
        guard let scope else { throw ClientError.stale }
        _ = try await draftJournal("group").replaceDraft(nil, in: scope) { $0 == Data(id.utf8) }
    }

    func perform(_ name: String, confirm: @MainActor (String, String) -> Bool) async throws -> AdminSnapshot {
        guard controls.proposals.contains(name) else { throw ClientError.invalidRequest }
        controls = RoundControls()
        if name == "check_receipt" { return try await read() }
        guard let shown = records else { throw ClientError.stale }
        if name == "resume_group", let operation { return try await resume(operation, confirm: confirm) }
        if name == "retry_failed", let operation {
            preview = try await group(shown, prior: operation)
            return try snapshot()
        }
        guard let kind = RoundEffect(rawValue: name) else { throw ClientError.invalidRequest }
        return try await commit(kind, shown: shown, confirm: confirm)
    }

    private func commit(_ kind: RoundEffect, shown: RoundRecords,
                        confirm: @MainActor (String, String) -> Bool) async throws -> AdminSnapshot {
        let expected = try await intent(kind, shown)
        if [.create_rework, .prepare_group].contains(kind), preview != expected { throw WatchIssue.changed }
        try await validate()
        let explanation = ([shown.title] + expected.lines).joined(separator: "\n")
        guard confirm(kind.title, explanation) else { return try snapshot(.cancelled) }
        try await validate()
        guard let scope else { throw ClientError.stale }
        let action = try OwnerAction(expected.method, project: api.project, subject: round, fields: expected.fields) { [self] in
            try await recheck(expected, against: shown)
        }
        let feature = try commandJournal.feature(kind)
        let result = try await action.send(using: api.client, scope: scope, feature: feature)
        try await settle(result, kind: kind)
        return try snapshot(pending ? .pending : .recorded, completionMessage(kind))
    }

    private func recheck(_ expected: RoundIntent, against shown: RoundRecords) async throws {
        try await validate()
        let latest = try await RoundRecords.fetch(api, round: round, search: shown.search)
        guard latest == shown, try await intent(expected.kind, latest) == expected else { throw WatchIssue.changed }
        try await validate()
    }

    private func completionMessage(_ kind: RoundEffect) -> String {
        if pending { return "Check the original receipt before continuing." }
        if [.approve_context, .approve_direction, .migrate_context, .keep_context].contains(kind) {
            return "Review the refreshed targets again before deciding."
        }
        return "Recorded."
    }

    enum Recovery { case none, receipt, absent }

    func recover() async throws -> Recovery {
        guard let saved = try await commandJournal.pending() else { pending = false; return .none }
        pending = true
        try await validate()
        do {
            // Only the transport can verify an authoritative absence and rule out an in-flight send.
            switch try await commandJournal.recover(saved.id, retiringAbsence: true) {
            case .absent:
                try await validate()
                pending = false
                preview = nil
                operation = nil
                receipt = []
                return .absent
            case .pending(let pendingID):
                try await validate()
                try await settle(.pending(pendingID), kind: saved.state)
            case .committed(let committedID, let data):
                try await validate()
                try await settle(.committed(committedID, data), kind: saved.state)
            }
        } catch {
            pending = try await commandJournal.hasPending()
            throw error
        }
        return .receipt
    }

    private func settle(_ result: OwnerResult, kind: RoundEffect) async throws {
        try await validate()
        pending = true
        preview = nil
        guard case let .committed(id, data) = result else { return }
        switch kind {
        case .prepare_group:
            try await prepared(data)
        case .delete_round:
            _ = try await deletionReceipt()
            guard deleted else { return }
        case .send_result: receipt = Self.delivery(data)
        case .create_rework: receipt = ["Rework tickets recorded."] + data["created_task_ids"].array.compactMap(\.string)
        case .create_successor: receipt = ["Follow-up created · " + (data.text("title") ?? "Draft")]
        default: receipt = [kind.title + " · Recorded"]
        }
        if receipt.isEmpty { receipt = ["Recorded."] }
        try await validate()
        try await commandJournal.retire(id)
        pending = false
        didChange = true
    }

    private func prepared(_ data: WatchValue) async throws {
        let operationID = try data.requiredText("id")
        guard data["round_id"] == .string(round), data["project_id"] == .string(api.project) else { throw WatchIssue.changed }
        if records == nil { records = try await RoundRecords.fetch(api, round: round) }
        try await showOperation(operationID)
    }

    func deletionReceipt() async throws -> AdminSnapshot {
        let data = try await api.query("media_round_deletion_get", ["round_id": .string(round)])
        guard data["project_id"] == .string(api.project), data["round_id"] == .string(round),
              let done = data["deleted"].bool else { throw WatchIssue.changed }
        if done, !deleted {
            try await store(nil, purpose: "text")
            try await store(nil, purpose: "group")
            form = RoundForm()
            operation = nil
            deleted = true
        }
        receipt = [done ? "Round deleted" : "Deletion in progress"]
        if let state = data.text("cleanup_state") { receipt.append("File cleanup · " + mediaTitle(state)) }
        if let reason = data.text("reason") { receipt.append(reason) }
        for (key, count) in data["counts"].fields.sorted(by: { $0.key < $1.key }) {
            if let value = count.integer { receipt.append(mediaTitle(key) + " · \(value)") }
        }
        return try snapshot(done ? .recorded : .pending)
    }
}
