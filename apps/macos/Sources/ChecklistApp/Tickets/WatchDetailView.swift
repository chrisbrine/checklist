import SwiftUI

struct WatchDetailView: View {
    let model: WatchModel
    let entry: WatchNavigation.Entry
    let detail: WatchDetail
    let focus: FocusState<WatchFocus?>.Binding

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            switch entry.destination {
            case .ticket(let id): ticket(id)
            case .triage(let id): triage(id)
            case .batch: batch
            case .epic(let id): epic(id)
            case .project(let id):
                ProjectInfoView(project: model.project, id: id, detail: detail, client: model.client,
                                connected: model.status == .current, refresh: model.refresh)
            case .evidence(let target):
                EvidenceView(target: target, client: model.client,
                             connected: model.status == .current && detail.issues["Evidence"] == nil)
                issue("Evidence")
            }
            paging(previous: model.detailPreviousAvailable ? { model.pageDetail(forward: false) } : nil,
                   next: detail.next == nil ? nil : { model.pageDetail(forward: true) })
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func ticket(_ id: WatchID) -> some View {
        let row = WatchRow(detail.primary, project: id.project)
        return VStack(alignment: .leading, spacing: 18) {
            heading([detail.primary.text("key"), row?.title].compactMap { $0 }.joined(separator: " · "))
            if let row { Text(row.status).font(.headline) }
            T3TicketActions(ticket: T3Ticket(id: id, ticket: detail.primary), client: model.client,
                            connected: model.status == .current, refresh: model.refresh).id(id)
            CodexHandoffView(id: id, model: model).id(id)
            Picker("Ticket details", selection: Binding(get: { entry.panel }, set: model.setPanel)) {
                ForEach(TicketPanel.allCases, id: \.self) { Text($0.rawValue).tag($0) }
            }
            .labelsHidden()
            .pickerStyle(.menu)
            .focused(focus, equals: .details)
            switch entry.panel {
            case .summary: ticketSummary(id)
            case .history: history
            case .attachments: attachments(id)
            case .evidence: work(id)
            }
        }
    }

    @ViewBuilder private func ticketSummary(_ id: WatchID) -> some View {
        let task = detail.primary
        if let reason = task["status_reason"].text("text", "reason") ?? task.text("status_reason") {
            LabeledContent("Status reason", value: reason)
        }
        if let brief = task.text("brief", "body", "description") { Text(brief).textSelection(.enabled) }
        if !task["acceptance"].array.isEmpty {
            facts("Acceptance criteria", rows: task["acceptance"].array,
                  fields: ["id", "title", "text", "criterion", "description", "required"])
        }
        if let assignee = task["planned_assignee"].text("display", "label", "kind", "session_id") ??
            task.text("planned_assignee", "assignee") {
            LabeledContent("Planned assignee", value: assignee)
        }
        if let attempt = task.text("active_attempt_id") { LabeledContent("Active attempt", value: attempt) }
        if let epic = WatchRow(task, project: id.project)?.epic {
            link(.epic(epic), task.text("epic_name") ?? "Primary Epic", source: .row(.epic(epic)))
        }
        if let triageID = task.text("triage_id") {
            let triage = WatchDestination.triage(WatchID(id.project, triageID))
            link(triage, task.text("triage_name") ?? "Current Triage", source: .row(triage))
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
        let relations = detail.sections["Relations"]?["relations"].array ?? []
        if !relations.isEmpty {
            section("Links") {
                ForEach(Array(relations.enumerated()), id: \.offset) { _, relation in
                    let other = relation["source_task_id"].string.opaqueID == id.id.opaqueID ? relation["target_task_id"] : relation["source_task_id"]
                    if let task = other.string {
                        let destination = WatchDestination.ticket(WatchID(id.project, task))
                        link(destination, relation.text("target_key", "source_key") ?? task, source: .row(destination))
                    }
                    facts(relation, fields: ["relation", "kind", "reason", "state"])
                }
            }
        }
        issue("Relations")
    }

    @ViewBuilder private func triage(_ id: WatchID) -> some View {
        let row = WatchRow(detail.primary, project: id.project)
        heading(row?.title ?? "Triage")
        if let row { Text(row.orchestrator).font(.headline) }
        if let purpose = detail.primary.text("purpose") { section("Purpose") { Text(purpose).textSelection(.enabled) } }
        Picker("Triage details", selection: Binding(get: { entry.panel }, set: model.setPanel)) {
            Text("Members & batches").tag(TicketPanel.summary)
            Text("History & notes").tag(TicketPanel.history)
        }
        .pickerStyle(.menu)
        .labelsHidden()
        .focused(focus, equals: .details)
        if entry.panel == .history {
            history
        } else {
            triageMembersAndBatches(id)
        }
    }

    @ViewBuilder private func triageMembersAndBatches(_ id: WatchID) -> some View {
        let members = detail.primary["members"].array
        section("Current members") {
            if members.isEmpty { Text("No current members").foregroundStyle(.secondary) }
            ForEach(Array(members.enumerated()), id: \.offset) { _, member in
                let ticket = member["task"].fields.isEmpty ? member : member["task"]
                if let taskID = ticket.text("task_id", "id") {
                    let destination = WatchDestination.ticket(WatchID(id.project, taskID))
                    let label = [ticket.text("key", "task_key"), ticket.text("title"), ticket.text("status_name", "status_category")]
                        .compactMap { $0 }.joined(separator: " · ")
                    link(destination, label.isEmpty ? taskID : label, source: .row(destination))
                }
            }
        }
        facts("Prior membership", rows: detail.primary["membership_history"].array,
              fields: ["task_key", "task_id", "joined_at", "exited_at", "exited_reason", "exit_reason", "reason", "actor"])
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
                    facts(item, fields: ["state", "created_at", "submitted_at"])
                }
            }
        }
    }

    private var batch: some View {
        let batch = detail.primary
        return VStack(alignment: .leading, spacing: 18) {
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
        heading(detail.primary.text("name", "title", "key") ?? "Epic")
        if let brief = detail.primary.text("brief", "summary", "description") { Text(brief).textSelection(.enabled) }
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
                link(destination, [row.value.text("key"), row.title, row.status].compactMap { $0 }.joined(separator: " · "),
                     source: .row(destination))
            }
        }
    }

    @ViewBuilder private var history: some View {
        let result = detail.sections["History"] ?? .null
        let events = result["events"].array
        let messages = result["messages"].array
        let linked = Set(events.compactMap { ($0["data"]["message_id"].string ?? $0["payload"]["message_id"].string).opaqueID })
        issue("History")
        if events.isEmpty && messages.isEmpty && detail.issues["History"] == nil {
            Text("No history or notes").foregroundStyle(.secondary)
        }
        ForEach(Array(events.enumerated()), id: \.offset) { _, event in
            VStack(alignment: .leading, spacing: 5) {
                Text(event.text("kind", "type")?.replacingOccurrences(of: "_", with: " ").capitalized ?? "History entry")
                    .font(.headline)
                facts(event, fields: ["at", "occurred_at", "created_at", "actor_display", "actor", "origin", "revision"])
                facts(event["data"], fields: ["reason", "status", "state", "verdict", "manifest_id", "correction_of", "retraction_of"])
                if let id = event["data"]["message_id"].string ?? event["payload"]["message_id"].string,
                   let message = messages.first(where: { $0["id"].string.opaqueID == id.opaqueID }) { note(message) }
            }
        }
        ForEach(Array(messages.enumerated()), id: \.offset) { _, message in
            if !linked.contains((message["id"].string ?? "").opaqueID) { note(message) }
        }
    }

    @ViewBuilder private func note(_ message: WatchValue) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            Text(message.text("body", "text") ?? "Note").textSelection(.enabled)
            facts(message, fields: ["author", "actor_display", "origin", "created_at", "corrects_message_id",
                                    "retracts_message_id", "correction_of", "retraction_of", "delivery_state"])
            ForEach(Array(message["deliveries"].array.enumerated()), id: \.offset) { _, delivery in
                facts(delivery, fields: ["recipient_display", "recipient_session_id", "state", "acknowledged_at"])
            }
            if message.text("delivery_state") == nil && message["deliveries"].array.isEmpty,
               message["saved_for_pickup"].bool == true {
                Text("Saved for pickup").foregroundStyle(.secondary)
            }
        }
    }

    @ViewBuilder private func attachments(_ id: WatchID) -> some View {
        let result = detail.sections["Attachments"] ?? .null
        let rows = result["attachments"].array + result["items"].array + result.array
        if rows.isEmpty && detail.issues["Attachments"] == nil { Text("No attachments").foregroundStyle(.secondary) }
        ForEach(Array(rows.enumerated()), id: \.offset) { _, item in
            if let target = EvidenceTarget(item, ticket: id) {
                link(.evidence(target), target.name, source: .row(.evidence(target)))
                facts(target.metadata, fields: ["availability", "revision", "sha256"])
            } else {
                facts(item, fields: ["name", "availability", "revision", "sha256"])
            }
        }
        issue("Attachments")
    }

    @ViewBuilder private func work(_ id: WatchID) -> some View {
        let value = detail.sections["Work & evidence"] ?? .null
        issue("Work & evidence")
        if let health = detail.sections["Work health"] {
            section("Work health") {
                facts(health,
                      fields: ["state", "reason", "assessed_at", "evaluated_at", "last_progress_at", "next_check_at"])
                facts(health["health"], fields: ["state", "reason", "last_progress_at"])
                facts(health["target"], fields: ["attempt_id", "session_id", "state"])
            }
        }
        issue("Work health")
        let fields: [(String, String)] = [("attempts", "Attempts"), ("manifests", "Submissions"),
            ("review_requests", "Review gates"), ("reviews", "Verdicts"), ("findings", "Findings"),
            ("finding_resolutions", "Finding resolutions"), ("records", "Retained work records")]
        ForEach(fields, id: \.0) { key, name in
            let rows = value[key].array + value["collections"][key].array
            if !rows.isEmpty {
                workRecords(name, rows: rows, ticket: id)
            }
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

    private func link(_ destination: WatchDestination, _ title: String, source: WatchFocus) -> some View {
        Button { model.open(destination, from: source) } label: {
            Label(title, systemImage: "chevron.right").frame(maxWidth: .infinity, alignment: .leading)
        }
        .buttonStyle(.borderless)
        .focused(focus, equals: source)
    }

    @ViewBuilder private func issue(_ field: String) -> some View {
        if let issue = detail.issues[field] { LabeledContent(field, value: issue.title).foregroundStyle(.secondary) }
    }
}

func heading(_ title: String) -> some View {
    Text(title).font(.title.bold()).accessibilityAddTraits(.isHeader)
}

func section<Content: View>(_ title: String, @ViewBuilder _ content: () -> Content) -> some View {
    VStack(alignment: .leading, spacing: 9) {
        Text(title).font(.headline).accessibilityAddTraits(.isHeader)
        content()
    }
    .frame(maxWidth: .infinity, alignment: .leading)
}

func label(_ key: String) -> String { key.replacingOccurrences(of: "_", with: " ").capitalized }

@ViewBuilder
func facts(_ value: WatchValue, fields: [String]) -> some View {
    if let text = value.display { Text(text).textSelection(.enabled) }
    else {
        VStack(alignment: .leading, spacing: 3) {
            ForEach(fields, id: \.self) { key in
                if let text = value[key].display {
                    fact(key, text: text)
                }
            }
        }
    }
}

private func fact(_ key: String, text: String) -> some View {
        ViewThatFits(in: .horizontal) {
            LabeledContent(label(key), value: text).fixedSize(horizontal: true, vertical: false)
            VStack(alignment: .leading) {
                Text(label(key)).foregroundStyle(.secondary)
                Text(text)
            }
        }
        .textSelection(.enabled)
}

@ViewBuilder
func facts(_ title: String, rows: [WatchValue], fields: [String]) -> some View {
    if !rows.isEmpty {
        section(title) {
            ForEach(Array(rows.enumerated()), id: \.offset) { _, value in facts(value, fields: fields) }
        }
    }
}
