import ChecklistIntegrations
import ChecklistTransport
import SwiftUI

struct WatchDetailView: View {
    let model: WatchModel
    let entry: WatchNavigation.Entry
    let detail: WatchDetail
    let focus: FocusState<WatchFocus?>.Binding
    @State var ticketStorageReader = UUID()
    @Environment(\.workspaceRoutes) private var routes

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            switch entry.destination {
            case .ticket(let id): ticket(id)
            case .triage(let id): triage(id)
            case .batch: batch
            case .epic(let id): epic(id)
            case .project(let id): projectInfo(id)
            case .evidence(let target):
                EvidenceView(target: target, client: model.client,
                             connected: model.status == .current && detail.issues["Evidence"] == nil) { file in
                    AnyView(DetailEvidenceInspection(file: file, name: target.name))
                }
                issue("Evidence")
            }
            paging(previous: model.detailPreviousAvailable ? { model.pageDetail(forward: false) } : nil,
                   next: detail.next == nil ? nil : { model.pageDetail(forward: true) })
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func projectInfo(_ id: WatchID) -> some View {
        let row = model.projects.value?.first { $0.id == id }
        let bridge = WorkspaceDeskBridge.projectInfo(watcher: model, close: model.close,
            settings: { routes.open(.projectSettings(WatchID($0, $0))) }, refresh: model.refresh)
        let project = row.map { WorkspacePageRegistry.project($0) } ?? PageProject(id: id.project, name: id.project)
        return ProjectInfoPlace(project: project, preference: routes.state?.workspacePages.projectInfo,
            host: (row == nil ? nil : currentClient, routes.runtime?.connection.desktopEvents), bridge: bridge) {
            ProjectInfoView(project: row, id: id, detail: detail,
                            host: (model.client, model.status == .current, model.refresh), projectStorage: {
                guard let row, let client = currentClient, routes.runtime != nil else { return AnyView(EmptyView()) }
                return AnyView(ProjectStorageSettingsView(client: StorageClient(client, namespace: ticketStorageReader),
                    project: .init(id: id.project, name: row.title, archived: project.archived), open: { routes.open($0) }))
            })
        }
    }

    @ViewBuilder private func triage(_ id: WatchID) -> some View {
        let row = WatchRow(detail.primary, project: id.project)
        heading(row?.title ?? "Triage")
        if let row { Text(row.orchestrator).font(.headline) }
        if let purpose = detail.primary.text("purpose") { section("Purpose") { WatchRichText(text: purpose, showsSource: true) } }
        if let client = currentClient {
            GroupActionStrip(kind: .triage, id: id, record: detail.primary, client: client, refresh: model.refresh)
        }
        Picker("Triage details", selection: Binding(get: { entry.panel }, set: model.setPanel)) {
            Text("Members & batches").tag(TicketPanel.summary)
            Text("History & notes").tag(TicketPanel.history)
        }
        .pickerStyle(.menu).labelsHidden().focused(focus, equals: .details)
        if entry.panel == .history { history(.triage(id)) } else { triageMembersAndBatches(id) }
    }

    @ViewBuilder private func triageMembersAndBatches(_ id: WatchID) -> some View {
        let members = detail.primary["members"].array
        if let client = currentClient {
            TriageCurrentMembers(id: id, record: detail.primary, client: client, invalidation: model.invalidationID,
                                 onOpen: openTicket)
        } else {
            section("Current members") {
                if members.isEmpty { Text("No current members").foregroundStyle(.secondary) }
                ForEach(Array(members.enumerated()), id: \.offset) { _, member in
                    let ticket = member["task"].fields.isEmpty ? member : member["task"]
                    if let taskID = ticket.text("task_id", "id") {
                        let destination = WatchDestination.ticket(WatchID(id.project, taskID))
                        link(destination, triageMemberLabel(ticket, fallback: taskID), source: .row(destination))
                        facts(member, fields: ["joined_at", "join_reason"])
                    }
                }
            }
        }
        TriageMembershipHistory(id: id, record: detail.primary, onOpen: openTicket)
        let result = detail.sections["Batches"] ?? .null
        let page = result["batches"].array + result["items"].array
        let batches = page.isEmpty && detail.next == nil ? detail.primary["batches"].array : page
        issue("Batches")
        section("Fixed batches") {
            if batches.isEmpty { Text("No fixed batches").foregroundStyle(.secondary) }
            ForEach(Array(batches.enumerated()), id: \.offset) { _, item in
                if let batch = item.text("id", "batch_id") {
                    let label = item.text("name", "title", "key") ?? batch
                    let destination = WatchDestination.batch(WatchID(id.project, batch))
                    link(destination, label, source: .row(destination))
                    facts(item, fields: ["state", "phase", "triage_revision", "policy_revision", "digest", "created_at", "submitted_at"])
                }
            }
        }
    }

    private func triageMemberLabel(_ row: WatchValue, fallback: String) -> String {
        let label = [row.text("key", "task_key"), row.text("title"), row.text("status_name", "status_category")]
            .compactMap { $0 }.joined(separator: " · ")
        return label.isEmpty ? fallback : label
    }

    private var batch: some View {
        let batch = detail.primary
        return VStack(alignment: .leading, spacing: Spacing.group) {
            heading(batch.text("name", "title", "key") ?? "Fixed batch")
            facts(batch, fields: ["id", "phase", "lifecycle", "state", "revision", "digest", "created_at",
                                  "submitted_at", "finished_at", "reason"])
            facts("Fixed members", rows: batch["members"].array,
                  fields: ["task_key", "task_id", "target_manifest_id", "manifest_id", "target_hash", "state", "verdict", "reason"])
            facts("Dispatch", rows: [batch["dispatch"]].filter { !$0.fields.isEmpty },
                  fields: ["state", "actor", "created_at", "session_id"])
            facts("Disposition", rows: [batch["disposition"]].filter { !$0.fields.isEmpty },
                  fields: ["state", "actor", "created_at", "reason"])
            let result = detail.sections["Batch details"] ?? .null
            ForEach(Array(["outcomes", "submissions", "verdicts", "reviews", "dispositions", "claims"].enumerated()), id: \.offset) { _, key in
                facts(label(key), rows: batch[key].array + result[key].array,
                      fields: ["title", "key", "task_id", "id", "state", "manifest_id", "verdict", "result", "reason",
                               "accepted", "completed", "created_at"])
            }
        }
    }

    @ViewBuilder private func epic(_ id: WatchID) -> some View {
        if let row = WatchRow(detail.primary, project: id.project) {
            WatchEpicRow(row: row, showsFullBrief: true)
            epicMembers(id)
        } else {
            empty("Epic unavailable")
        }
    }

    @ViewBuilder private func epicMembers(_ id: WatchID) -> some View {
        if let client = currentClient {
            GroupActionStrip(kind: .epic, id: id, record: detail.primary, client: client, refresh: model.refresh)
            EpicProgressSummary(id: id, record: detail.primary, client: client, invalidation: model.invalidationID)
        }
        HStack {
            Text("Member tickets").font(.headline)
            Spacer()
            Toggle("Done / Archived", isOn: Binding(get: { entry.archived }, set: model.setEpicArchived))
                .focused(focus, equals: .members(id))
        }
        if let page = detail.members {
            Text("\(page.matched) tickets").foregroundStyle(.secondary)
            if page.tasks.isEmpty { Text("No tickets in this view").foregroundStyle(.secondary) }
            ForEach(page.tasks) { row in
                let destination = WatchDestination.ticket(row.id)
                Button { model.open(destination, from: .row(destination)) } label: {
                    WatchTicketRow(row: row, itemNoun: model.integrationItemNoun(for: row))
                }
                .buttonStyle(.plain).focused(focus, equals: .row(destination))
            }
        }
    }

    @ViewBuilder private func work(_ id: WatchID) -> some View {
        issue("Work & evidence")
        issue("Work health")
        if let client = model.client {
            WorkReviewView(client: client, snapshot: .init(
                ticket: id, task: detail.primary, context: detail.sections["Work & evidence"] ?? .null,
                health: detail.sections["Work health"] ?? .null
            ), canWrite: currentClient != nil, hooks: .init(
                openEvidence: openEvidence, refresh: model.refresh,
                openRequirements: routes.state == nil ? nil : { routes.open(.projectWorkSettings(.init(id.project, id.project))) }
            ))
            DetailSourceEvidence(ticket: id, context: detail.sections["Work & evidence"] ?? .null,
                                 client: client, connected: currentClient != nil)
        } else if let rows = detail.sections["Work & evidence"]?["records"].array, !rows.isEmpty {
            workRecords("Retained work records", rows: rows, ticket: id)
        }
    }

    private func workRecords(_ name: String, rows: [WatchValue], ticket id: WatchID) -> some View {
        section(name) {
            ForEach(Array(rows.enumerated()), id: \.offset) { _, item in
                let record = item["data"].fields.isEmpty ? item : item["data"]
                facts(record, fields: ["id", "kind", "title", "state", "role", "holder", "session_id", "attempt_id",
                                      "manifest_id", "target_hash", "target_digest", "head_commit", "sha256",
                                      "revision", "result", "verdict", "severity", "summary", "description", "reason",
                                      "created_at", "started_at", "submitted_at", "ended_at"])
                let refs = record["evidence"]["artifact_refs"].array + record["artifact_refs"].array
                ForEach(Array(refs.enumerated()), id: \.offset) { _, ref in
                    if let target = EvidenceTarget(ref, ticket: id, reference: true) {
                        link(.evidence(target), target.name, source: .row(.evidence(target)))
                        facts(target.metadata, fields: ["revision", "object_version", "sha256"])
                    } else {
                        facts(ref, fields: ["artifact_id", "attachment_id", "sha256", "availability"])
                    }
                }
            }
        }
    }

    var currentClient: ChecklistClient? { model.status == .current ? model.client : nil }

    func openEvidence(_ target: EvidenceTarget) { model.open(.evidence(target), from: .row(.evidence(target))) }
    private func openTicket(_ ticket: WatchID) { model.open(.ticket(ticket), from: .row(.ticket(ticket))) }

    private func history(_ subject: NoteSubject) -> some View {
        WatchHistoryView(detail: detail, subject: subject, client: model.client, connected: currentClient != nil,
                         didChange: model.refresh)
    }

    @ViewBuilder private func ticketActions(_ id: WatchID) -> some View {
        if let client = model.client {
            TicketActions(client: client, target: .init(id: id, record: detail.primary,
                relations: detail.sections["Relations"] ?? .null), connected: currentClient != nil,
                refresh: model.refresh, open: openTicket)
            if currentClient != nil {
                TicketPrimaryEpicButton(id: id, record: detail.primary, client: client, refresh: model.refresh)
            }
        }
    }

    func link(_ destination: WatchDestination, _ title: String, source: WatchFocus) -> some View {
        Button { model.open(destination, from: source) } label: {
            Label(title, systemImage: "chevron.right").frame(maxWidth: .infinity, alignment: .leading)
        }
        .buttonStyle(.borderless)
        .focused(focus, equals: source)
    }

    @ViewBuilder func issue(_ field: String) -> some View {
        if let issue = detail.issues[field] { LabeledContent(field, value: issue.title).foregroundStyle(.secondary) }
    }
}

private extension WatchDetailView {
    func ticket(_ id: WatchID) -> some View {
        let row = WatchRow(detail.primary, project: id.project)
        return VStack(alignment: .leading, spacing: Spacing.group) {
            ticketHeading(row)
            ticketPanels
            switch entry.panel {
            case .summary:
                ticketActions(id)
                ticketSummary(id)
                T3TicketActions(ticket: T3Ticket(id: id, ticket: detail.primary), client: model.client,
                                connected: model.status == .current, refresh: model.refresh).id(id)
                NativeHandoffView(id: id, model: model).id(id)
            case .history: history(.ticket(id))
            case .attachments: attachments(id)
            case .evidence: work(id)
            }
        }
    }

    func ticketHeading(_ row: WatchRow?) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            if let key = detail.primary.text("key") {
                Text(key).checklistFont(.codeCaption).foregroundStyle(Color.checklistSecondaryText)
            }
            heading(row?.title ?? "Ticket")
            if let row {
                WatchTicketStatus(row: row)
                if let reason = row.statusReason {
                    WatchRichText(text: reason, role: .callout).foregroundStyle(Color.checklistSecondaryText)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    var ticketPanels: some View {
        ViewThatFits(in: .horizontal) {
            panelPicker.pickerStyle(.segmented).labelsHidden().fixedSize(horizontal: true, vertical: false)
            panelPicker.pickerStyle(.menu)
        }
        .focused(focus, equals: .details)
    }

    var panelPicker: some View {
        Picker("Ticket details", selection: Binding(get: { entry.panel }, set: model.setPanel)) {
            ForEach(TicketPanel.allCases, id: \.self) { Text($0.rawValue).tag($0) }
        }
    }

    @ViewBuilder private func ticketSummary(_ id: WatchID) -> some View {
        let task = detail.primary
        ticketContext(id)
        ExternalItemCardView(
            items: detail.externalItemRefs, ticketIsOpen: !(WatchRow(task, project: id.project)?.isClosed ?? false),
            providerManifests: model.integrationProviders, onOpenIntegrations: { routes.open(.settingsIntegrations) }
        )
        DetailTicketRequests(ticket: id, record: task, client: model.client, connected: currentClient != nil,
                             generation: detail.ticketGeneration)
        if let brief = task.text("brief", "body", "description") {
            section("Brief") { WatchRichText(text: brief, role: .body, showsSource: true) }
        }
        if !task["acceptance"].array.isEmpty {
            facts("Acceptance criteria", rows: task["acceptance"].array,
                  fields: ["id", "title", "text", "criterion", "description", "required"])
        }
        if !task["prerequisites"].array.isEmpty {
            section("Prerequisites") {
                ForEach(Array(task["prerequisites"].array.enumerated()), id: \.offset) { _, item in
                    if let taskID = item.text("task_id", "prerequisite_task_id", "prerequisite_id") {
                        let destination = WatchDestination.ticket(WatchID(id.project, taskID))
                        link(destination, item.text("key", "title", "name") ?? taskID, source: .row(destination))
                    }
                    facts(item, fields: ["required", "satisfied", "status_name", "reason"])
                }
            }
        }
        ticketRelations(id)
    }

    @ViewBuilder private func ticketRelations(_ id: WatchID) -> some View {
        let relations = detail.sections["Relations"]?["relations"].array ?? []
        if !relations.isEmpty {
            section("Links") {
                ForEach(Array(relations.enumerated()), id: \.offset) { _, relation in relationRow(relation, id: id) }
            }
        }
        issue("Relations")
    }

    @ViewBuilder
    func relationRow(_ relation: WatchValue, id: WatchID) -> some View {
        let source = relation["source_task_id"].string.opaqueID == id.id.opaqueID
        if let task = relation[source ? "target_task_id" : "source_task_id"].string {
            let target = WatchDestination.ticket(WatchID(id.project, task))
            link(target, relation.text(source ? "target_key" : "source_key") ?? task, source: .row(target))
        }
        facts(relation, fields: ["relation", "kind", "reason", "state"])
    }

    @ViewBuilder
    func ticketContext(_ id: WatchID) -> some View {
        let task = detail.primary
        if let holder = task["owner_note_destination"]["recipients"].array.first(where: {
            $0["role"].string == "handler"
        })?.text("display") {
            LabeledContent("Current holder", value: holder)
        }
        if let assignee = task["planned_assignee"].text("display", "label", "kind", "session_id") ??
            task.text("planned_assignee", "assignee") {
            LabeledContent("Planned assignee", value: assignee)
        }
        if let epic = WatchRow(task, project: id.project)?.epic {
            let epicRows = model.epics.value ?? model.tickets.value?.facets["epics"] ?? []
            let name = task.text("epic_name") ?? epicRows.first(where: { $0.id == epic })?.title
            link(.epic(epic), name ?? "Primary Epic", source: .row(.epic(epic)))
        }
        if let triage = currentTriage(id) {
            link(.triage(triage.id), triage.title, source: .row(.triage(triage.id)))
        } else if let triageID = task["triage_id"].string {
            let target = WatchDestination.triage(WatchID(id.project, triageID))
            link(target, task.text("triage_name") ?? "Current Triage", source: .row(target))
        }
    }

    func currentTriage(_ id: WatchID) -> WatchRow? {
        guard let page = model.tickets.value else { return nil }
        return page.triages.first { row in
            row.id.project.opaqueID == id.project.opaqueID
                && row.value["page_member_ids"].array.contains { $0.string.opaqueID == id.id.opaqueID }
        }
    }
}
