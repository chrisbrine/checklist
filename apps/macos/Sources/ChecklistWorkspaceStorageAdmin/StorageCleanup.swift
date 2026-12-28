import ChecklistPreferences
import ChecklistTransport
import ChecklistWatchCore
import ChecklistWorkspaceAdminHost
import Foundation

extension StorageVisit {
    func cleanupPage(_ next: StorageScreen, offset: Int) async throws -> StoragePage {
        switch next {
        case .files(let query): return try await files(query, offset: offset)
        case .missing: return try missingPage()
        case .receipts(let cursor): return try await receipts(cursor)
        case .receipt(let id, let section, let cursor): return try await results(id, section, cursor)
        case .archived(let cursor): return try await archived(cursor)
        case .jobs(let task): return try await jobs(task)
        case .job(let task, let key): return try await jobPage(task, key, offset)
        default: throw ClientError.stale
        }
    }

    private func files(_ query: MissingStorageQuery, offset: Int) async throws -> StoragePage {
        guard let selection = try await query.load(using: storage) else { throw ClientError.invalidResponse }
        try await validate(query.project)
        let label = query.historical ? "Historical catalogs" : "Required files"
        var page = StoragePage(label, .init(title: project?.name ?? label, actions: ["refresh"]))
        let rows = selection.rows.map { choice -> (StorageRow, StorageChoice?) in
            let row = choice.row
            return (.init(title: row.family.storageLabel, detail: "\(row.state.storageLabel) · \(row.record)"), .missing(choice))
        }
        var group = StorageGroup(title: "Missing files", selection: "select_missing")
        if rows.isEmpty { group.detail = "No issues on this page." }
        page.next = selection.next
        if page.next != nil && (offset + 1) * StoragePage.limit >= rows.count { group.actions = ["more_files"] }
        page.list(group, items: rows, page: offset)
        return page
    }

    private func missingPage() throws -> StoragePage {
        guard let missing else { throw ClientError.stale }
        let row = missing.row
        var group = StorageGroup(title: row.family.storageLabel, tone: "warning")
        group.show(row.data, ["state", "record_id", "revision", "last_known_sha256", "last_known_size"])
        group.show(row.data["loss"], ["found_at", "last_known_sha256", "last_known_size"])
        if row.data["task_id"].display != nil { group.actions.append("open_ticket") }
        if row.canSettle(project: missing.query.project) { group.actions.append("record_missing") }
        return StoragePage("Missing storage", group)
    }

    func linkAction(_ link: StorageLink) -> String? {
        switch link {
        case .ticket: "open_ticket"
        case .request: "open_request"
        case .note: "open_note"
        default: nil
        }
    }

    func follow(_ name: String) async throws -> AdminSnapshot {
        let link: StorageLink
        if case .missing = screen, let missing, let id = missing.row.data["task_id"].display {
            let selection = try await missing.query.load(using: storage)
            guard selection?.rows.contains(where: { $0.row.data == missing.row.data }) == true else { throw ClientError.stale }
            try await validate(missing.query.project)
            link = .ticket(project: missing.query.project, id: id)
        } else if case .jobs(let task) = screen {
            try await validate()
            link = .ticket(project: try projectKey(), id: task)
        } else {
            guard let alert = health?.attention, let chosen = alert.links.first(where: { linkAction($0.id) == name }),
                  let id = alert.latest["project_id"].display else { throw ClientError.stale }
            _ = try allowedProject(id)
            try await alert.verifyLink(chosen.id, using: storage)
            try await validate(id)
            link = chosen.id
        }
        try requireAccess()
        open(link)
        return try page.snapshot()
    }

    private func receipts(_ cursor: String?) async throws -> StoragePage {
        var fields = ["limit": String(StoragePage.limit)]
        fields["cursor"] = cursor
        let data = try await storage.read("ticket_cleanup_receipts", project: projectKey(), fields: fields)
        var summary = StorageGroup(title: project?.name ?? "Project", actions: ["refresh"])
        summary.show(data["maintenance"]["planning"], ["state", "admitted_count", "refused_count", "checked_at"])
        var page = StoragePage("Cleanup receipts", summary)
        var group = StorageGroup(title: "Recent passes", selection: "select_receipt")
        page.next = data["next_cursor"].display
        if page.next != nil { group.actions = ["more_receipts"] }
        let rows = try data["receipts"].array.map { record -> (StorageRow, StorageChoice?) in
            guard let id = record.text("id", "receipt_id") else { throw ClientError.invalidResponse }
            let title = record.text("completed_at", "created_at") ?? id
            return (.init(title: title, detail: record.text("state", "bytes_state", "cause") ?? id), .receipt(id))
        }
        if rows.isEmpty { group.detail = "No cleanup receipts." }
        page.list(group, items: rows, page: 0)
        return page
    }

    private func results(_ id: String, _ section: String, _ cursor: String?) async throws -> StoragePage {
        var fields = ["receipt_id": id, "section": section, "limit": String(StoragePage.limit)]
        fields["cursor"] = cursor
        let data = try await storage.read("ticket_cleanup_receipts", project: projectKey(), fields: fields)
        let receipt = data["receipt"]
        guard receipt.text("id", "receipt_id").opaqueID == id.opaqueID else { throw ClientError.stale }
        var group = StorageGroup(title: "Receipt", actions: ["refresh", "show_items", "show_objects", "show_cache"])
        group.show(receipt, ["id", "state", "status", "created_at", "selected_bytes", "cleared_bytes", "bytes_state", "item_count"])
        var page = StoragePage("Cleanup result", group)
        page.next = data["next_cursor"].display
        let actions = page.next == nil ? [] : ["more_results"]
        page.list(.init(title: section.storageLabel, actions: actions), items: resultRows(data[section]), page: 0)
        return page
    }

    private func resultRows(_ data: WatchValue) -> [(StorageRow, StorageChoice?)] {
        data.array.map { row in
            let detail = [row["state"].display, row["reason"].display, row["logical_bytes"].display.map { "\($0) bytes" }]
            let title = row.text("attachment_id", "id", "task_id", "object_id") ?? "Result"
            return (StorageRow(title: title, detail: detail.compactMap { $0 }.joined(separator: " · ")), nil)
        }
    }

    private func archived(_ cursor: String?) async throws -> StoragePage {
        var query = WatchQuery(project: try projectKey())
        query.surface = .archived
        query.grouping = .none
        let scope = TicketFetchScope(generation: UUID().uuidString, denied: [])
        let result = try await fetchTickets(client, query: query, cursor: cursor, scope: scope)
        try await validate()
        var page = StoragePage("Archive jobs", .init(title: project?.name ?? "Project", actions: ["refresh"]))
        page.next = result.page.next
        let rows = result.page.tasks.map { row -> (StorageRow, StorageChoice?) in
            (.init(title: row.title, detail: row.value["key"].display ?? row.status), .ticket(row.id.id))
        }
        var group = StorageGroup(title: "Archived tickets", selection: "select_job")
        if rows.isEmpty { group.detail = "No archived tickets." }
        if page.next != nil { group.actions = ["more_results"] }
        page.list(group, items: rows, page: 0)
        return page
    }

    private func jobs(_ task: String) async throws -> StoragePage {
        let id = try projectKey()
        let data = try await storage.read("cleanup_job_list", project: id, fields: ["task_id": task])
        try await validate(id)
        ticket = try await storage.read(["v1", "projects", id, "tickets", task], project: id)
        guard ticket["id"].string.opaqueID == task.opaqueID,
              ticket["project_id"].string.opaqueID == id.opaqueID else { throw ClientError.stale }
        var summary = StorageGroup(title: ticket["title"].display ?? task, actions: ["refresh", "open_ticket"])
        if ticket["archived"].bool == true { summary.actions.append("undo_archive") }
        summary.show(data, ["total_count"])
        var page = StoragePage("Archive cleanup", summary)
        let rows = try data["cleanup_jobs"].array.map { row -> (StorageRow, StorageChoice?) in
            guard let key = row["id"].display, row["task_id"].string.opaqueID == task.opaqueID,
                  row["project_id"].string.opaqueID == id.opaqueID else { throw ClientError.stale }
            return (.init(title: row["state"].display?.storageLabel ?? "Cleanup job", detail: key), .job(key))
        }
        page.list(.init(title: "Jobs", selection: "select_job"), items: rows, page: 0)
        return page
    }

    private func jobPage(_ task: String, _ key: String, _ offset: Int) async throws -> StoragePage {
        let id = try projectKey()
        job = try await storage.read("cleanup_job_get", project: id, fields: ["cleanup_job_id": key])
        guard job["project_id"].string.opaqueID == id.opaqueID, job["task_id"].string.opaqueID == task.opaqueID,
              job["id"].string.opaqueID == key.opaqueID else { throw ClientError.stale }
        var group = StorageGroup(title: job["state"].display?.storageLabel ?? "Cleanup", actions: ["refresh"])
        group.show(job, ["id", "not_before", "selected_logical_original_bytes", "removed_logical_original_bytes", "physical_reclamation"])
        if job["can_cancel_remaining"].bool == true { group.actions.append("cancel_job") }
        if job["state"].string == "suspended" { group.actions.append("retry_job") }
        var page = StoragePage("Cleanup job", group)
        page.list(.init(title: "Results"), items: resultRows(job["items"]), page: offset)
        return page
    }
}
