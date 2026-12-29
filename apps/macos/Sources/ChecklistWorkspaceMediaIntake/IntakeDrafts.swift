import ChecklistMedia
import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation

extension IntakeVisit {
    func editor(_ section: IntakeSection, creating: Bool = false) async throws {
        state.start(section)
        uploads = [:]
        if creating { state.type = .null }
        if [.starter, .type, .adopt, .round].contains(section) { state.round = .null }
        if section == .type || section == .adopt {
            let revision = state.type["draft_revision"]
            state.starter = .generic
            state.fields = ["title": revision["schema"].text("name") ?? state.type.text("title") ?? "",
                            "rubric": revision["rubric"].string ?? ""]
            try state.definition(creating ? state.starter.schema(title: "") : revision["schema"])
        }
        if section != .adopt { try await restore() }
    }

    func restore() async throws {
        guard let scope else { throw ClientError.revoked }
        let target = try state.editor(project: api.project)
        let saved = try await draftJournal(for: target).readDraft(in: scope)
        try await validate()
        state.savedDraft = saved?.ownerDigest
        if state.section == .plan {
            if let saved { try state.resumeMapping(saved) }
            else if state.row != .null { state.selectRow(state.row) }
            return
        }
        guard let saved else { return }
        let values = try JSONDecoder().decode([String: String].self, from: saved)
        let controls = IntakeControls(state)
        guard controls.drafts.values.contains(where: { Set($0.keys) == Set(values.keys) })
        else { throw WatchIssue.changed }
        state.fields = values
    }

    func draft(_ name: String, _ values: [String: String]) async throws -> AdminSnapshot {
        guard !requiresRefresh, AdminFields.validDraft(name, values: values, in: controls?.drafts ?? [:]),
              try JSONEncoder().encode(values).count <= 65_536 else { throw WatchIssue.changed }
        try await validate()
        if try await hasPending() { return try waiting() }
        if let ref = values["ref"] {
            guard let id = controls?.refs[name]?[ref] else { throw WatchIssue.changed }
            try await select(name, id: id)
            return try show(.saved)
        }
        return try await save(values)
    }

    private func save(_ values: [String: String]) async throws -> AdminSnapshot {
        guard let scope else { throw ClientError.revoked }
        if let mapping = values["mapping"], !["true", "false"].contains(mapping) { throw WatchIssue.changed }
        let target = try state.editor(project: api.project)
        var next = state
        next.fields = values
        let data = try next.draftBytes()
        guard try await draftJournal(for: target).replaceDraft(data, matchingDigest: state.savedDraft, in: scope)
        else { throw WatchIssue.changed }
        try await validate()
        next.savedDraft = data?.ownerDigest
        state = next
        return try show(.saved, saving: true)
    }

    private func select(_ name: String, id: String) async throws {
        switch name {
        case "select_type":
            if state.section == .round {
                state.type = try await api.exact(.type(id))
                guard state.enabled else { throw WatchIssue.changed }
                try await editor(.round)
            } else { try await selectType(id) }
        case "select_state":
            state.filter = id
            state.roundOffset = 0
            try await rounds()
        case "select_round": try await selectRound(id)
        case "select_intake": state.intakeID = id
        default: try await selectDetail(name, id: id)
        }
    }

    private func selectDetail(_ name: String, id: String) async throws {
        switch name {
        case "select_starter": try await selectStarter(id)
        case "select_source": try await selectSource(id)
        case "select_item": try await selectItem(id)
        case "select_ticket": state.ticket = try state.tickets.exact(id)
        case "select_row":
            guard let plan = state.plan else { throw WatchIssue.changed }
            state.selectRow(try plan.rows.exact(id))
            try await restore()
        case "select_slot":
            state.slot = id
            _ = try await save(state.fields)
        default: throw WatchIssue.changed
        }
    }

    private func selectStarter(_ id: String) async throws {
        guard let starter = MediaStarter.allCases.first(where: { $0.wireID == id }) else { throw WatchIssue.changed }
        state.starter = starter
        if state.section == .type { try state.definition(starter.schema(title: state.title)) }
        try await restore()
    }

    private func selectSource(_ id: String) async throws {
        guard let source = MediaIntakeInput(rawValue: id) else { throw WatchIssue.changed }
        state.input = source
        state.fields = [:]
        state.offset = 0
        try await restore()
    }

    private func selectItem(_ id: String) async throws {
        if id.isEmpty { state.item = .null; return }
        let row = try state.items.exact(id)
        let exact = try await api.exact(.item(round: state.round.requiredText("id"), id: id))
        guard row["revision"] == exact["revision"] else { throw WatchIssue.changed }
        state.item = exact
    }
}
