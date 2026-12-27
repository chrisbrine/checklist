import ChecklistMedia
import ChecklistOwner
import ChecklistTransport
import Foundation

extension IntakeVisit {
    func open(_ destination: IntakeDestination) async throws {
        state = IntakeState()
        try await navigation()
        switch destination {
        case .reviewTypes: try await selectType(state.types.first?["id"].string)
        case .newRound(let id):
            let first = state.types.first { $0["enabled"].bool == true }
            try await selectType(id ?? first?["id"].string)
            if state.enabled { try await editor(.round) }
        case .newItem(let id):
            try await direct(id)
            try await editor(.item)
        case .intake(let id):
            try await direct(id)
            if let intake = state.activeIntake { try await loadPlan(intake) }
            else { try await editor(.source) }
        case .publish(let id):
            try await direct(id)
            try await ready()
        case .linkTicket(let id, let item):
            try await direct(id, link: true)
            try await linkPicker(item, selected: false)
        case .linkItemTicket(let id, let item):
            try await direct(id, link: true)
            try await linkPicker(item, selected: true)
        }
        requiresRefresh = false
    }

    private func navigation() async throws {
        let result = try await api.query("media_navigation")
        try await validate()
        state.projectRevision = try result.requiredRevision()
        state.types = try result.requireArray("types").checked(project: api.project)
    }

    func home(type: String? = nil, round: String? = nil) async throws {
        state.start(.home)
        uploads = [:]
        try await navigation()
        let found = state.types.first { $0["id"].string.opaqueID == type.opaqueID }
        try await selectType((found ?? state.types.first)?["id"].string, round: round)
        requiresRefresh = false
    }

    func selectType(_ id: String?, round: String? = nil) async throws {
        guard let id else { state.type = .null; state.round = .null; return }
        _ = try state.types.exact(id)
        state.type = try await api.exact(.type(id))
        try await validate()
        state.filter = state.type["state"].string == "retired" ? "canceled" : "draft"
        state.roundOffset = 0
        try await rounds(selected: round)
    }

    func rounds(selected: String? = nil) async throws {
        let page = try await api.query("media_round_page", [
            "type_id": state.type["id"], "state": .string(state.filter), "offset": .integer(Int64(state.roundOffset))
        ])
        try await validate()
        let rows = try page.requireArray("rows").checked(project: api.project)
        guard page["offset"].integer == Int64(state.roundOffset), let more = page["has_more"].bool,
              !more || rows.count == 100,
              rows.allSatisfy({ $0["type_id"] == state.type["id"] && $0["state"].string == state.filter })
        else { throw WatchIssue.changed }
        state.rounds = rows
        state.moreRounds = more
        state.round = .null
        state.intakeID = nil
        let exact = rows.first { $0["id"].string.opaqueID == selected.opaqueID }
        if let id = (exact ?? rows.first)?["id"].string { try await selectRound(id) }
    }

    func selectRound(_ id: String) async throws {
        let row = try state.rounds.exact(id)
        let header = try await api.exact(.roundHeader(id))
        try await validate()
        guard header["type_id"] == state.type["id"], header["state"] == row["state"],
              header["revision"] == row["revision"] else { throw WatchIssue.changed }
        state.round = header
        state.intakeID = state.activeIntake ?? header["intakes"].array.last?["id"].string
    }

    func direct(_ id: String, link: Bool = false) async throws {
        let header = try await api.exact(.roundHeader(id))
        let type = try header.requiredText("type_id")
        _ = try state.types.exact(type)
        state.type = try await api.exact(.type(type))
        try await validate()
        state.round = header
        guard state.enabled, link ? state.live : state.draft else { throw WatchIssue.changed }
        state.intakeID = state.activeIntake ?? header["intakes"].array.last?["id"].string
    }

    func ready() async throws {
        let id = try state.round.requiredText("id")
        guard state.draft, state.round["context_attention"].bool != true,
              state.round["project_context_approval_required"].bool != true else {
            throw IntakeProblem("Review and approve the project context in Media review first.")
        }
        let current = try await MediaPublication.read(api.client, project: api.project, round: id)
        try await validate()
        guard current.revision == state.round["revision"].integer,
              current.contextToken.opaqueID == state.round["observed_context_token"].string.opaqueID else { throw WatchIssue.changed }
        state.start(.ready)
        state.publication = current
    }

    func linkPicker(_ item: String? = nil, selected: Bool = false) async throws {
        state.start(.links)
        guard state.live else { throw WatchIssue.changed }
        if let item {
            let exact = try await api.exact(.item(round: state.round.requiredText("id"), id: item))
            state.items = [exact]
            if selected { state.item = exact }
        } else { try await loadItems() }
        try await loadTickets()
    }

    func loadItems() async throws {
        let round = try state.round.requiredText("id")
        var fields: [String: WatchValue] = ["round_id": .string(round), "limit": .integer(50)]
        fields["cursor"] = state.itemPage.current.map(WatchValue.string)
        let page = try await MediaPage(api.query("media_item_page", fields), round: round)
        try await validate()
        state.items = page.rows.map(\.record)
        state.itemPage.next = page.next
        state.item = .null
    }

    func loadTickets() async throws {
        let records = try await api.tickets(text: state.search, after: state.ticketPage.current)
        try await validate()
        state.tickets = try records.requireArray("tasks").checked(project: api.project)
        state.ticketPage.next = records["next_cursor"].string
        state.ticket = .null
    }

    func loadPlan(_ id: String, offset: Int = 0) async throws {
        let current = try await IntakePlan.read(id, round: state.round.requiredText("id"), api: api)
        try await validate()
        state.start(.plan)
        state.intakeID = id
        state.plan = current
        state.offset = offset < current.rows.count ? offset : 0
        try await firstRow()
    }

    func firstRow() async throws {
        guard let plan = state.plan else { return }
        let page = plan.rows.dropFirst(state.offset).prefix(IntakeState.pageSize)
        let rows = page.filter { $0["capture_state"].string != "committed" }
        let next = rows.first { $0["disposition"].string == "unresolved" } ?? rows.first
        state.selectRow(plan.editable ? (next ?? .null) : .null)
        if state.row != .null { try await restore() }
    }
}
