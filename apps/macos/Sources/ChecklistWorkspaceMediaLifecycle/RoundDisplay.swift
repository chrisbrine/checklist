import ChecklistMedia
import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation

struct RoundDisplay: Encodable {
    var title = "Media round"
    var target = ""
    var state = ""
    var section = ""
    var fields: [String: String] = [:]
    var items: [RoundChoice] = []
    var groups: [RoundChoice] = []
    var tickets: [RoundChoice] = []
    var epics: [RoundChoice] = []
    var context: [String] = []
    var blockers: [String] = []
    var links: [String] = []
    var preview: [String] = []
    var receipts: [String] = []
    var moves: [String] = []
}

struct RoundControls {
    var drafts: [String: [String: Int]] = [:]
    var proposals: [String] = []

    mutating func offer(_ records: RoundRecords) {
        drafts["edit_round"] = RoundForm.limits
        if records.active {
            proposals += ["cancel_round", "approve_direction", "link_ticket", "clear_link"]
            drafts["find_tickets"] = RoundForm.limits
            if records.header["project_context_approval_required"].bool == true { proposals.append("approve_context") }
            if records.attention { proposals += ["migrate_context", "keep_context"] }
        }
        if records.state == "open" {
            drafts["load_operation"] = RoundForm.limits
            if !records.attention {
                drafts["preview_group"] = RoundForm.limits
                drafts["preview_rework"] = RoundForm.limits
                if records.closure?.isBlocked == false { proposals.append("close_round") }
            }
            if records.hasDestinations {
                proposals.append("send_result")
            }
        }
        if ["open", "closed"].contains(records.state), !records.attention { proposals.append("create_successor") }
        if ["closed", "canceled"].contains(records.state) { proposals.append("archive_round") }
        if !records.active { proposals.append("delete_round") }
    }

    mutating func paging(_ form: RoundForm) {
        guard !form.moves.isEmpty else { return }
        var limits = drafts["edit_round"] ?? [:]
        limits["move"] = 32
        drafts["navigate"] = limits
    }
}

extension RoundVisit {
    func snapshot(_ status: AdminStatus = .ready, _ message: String = "") throws -> AdminSnapshot {
        var view = RoundDisplay(target: target)
        controls = RoundControls()
        form.moves = []
        if let records {
            view.title = records.title
            view.state = mediaTitle(records.state)
        }
        if pending {
            controls.proposals = ["check_receipt"]
            view.receipts = ["Waiting for the original receipt."]
        } else if let preview {
            view.preview = Array(form.slice(preview.lines, "preview"))
            if preview.kind != .prepare_group || !preview.fields["items", default: .null].array.isEmpty {
                controls.proposals = [preview.kind.rawValue]
            }
            controls.drafts["back"] = ["section": 20]
        } else if !receipt.isEmpty {
            try showReceipt(&view)
        } else if let records {
            controls.offer(records)
            editView(records, into: &view)
        }
        controls.paging(form)
        view.moves = form.moves
        return try AdminSnapshot(display: view, drafts: controls.drafts, proposals: controls.proposals,
                                 status: status, message: message)
    }

    private func showReceipt(_ view: inout RoundDisplay) throws {
        view.receipts = Array(form.slice(receipt, "receipts"))
        if !deleted { controls.drafts["back"] = ["section": 20] }
        if let operation {
            let plan = MediaBulkPlan(operation: operation)
            if try !plan.unsent(in: api.project).isEmpty { controls.proposals.append("resume_group") }
            if plan.retryBlocked == nil { controls.proposals.append("retry_failed") }
        }
        if operation != nil || deleted { controls.proposals.append("check_receipt") }
    }

    private func editView(_ records: RoundRecords, into view: inout RoundDisplay) {
        view.section = form["section"]
        view.fields = form.values
        view.items = form.choices(records.rows, "items")
        view.epics = form.choices(records.epics, "epics")
        view.tickets = form.choices(records.tickets, "tickets")
        var groups: [[String: WatchValue]] = []
        for choice in view.items {
            guard let row = form.seen[choice.ref], !row.group.isEmpty, !groups.contains(row.group) else { continue }
            groups.append(row.group)
            view.groups.append(.init(ref: choice.ref, title: row.groupName))
        }
        view.links = records.links + Self.delivery(records.header["last_result_sent"])
        if view.links.isEmpty { view.links = ["No linked tickets."] }
        view.blockers = records.blockers
        view.context = records.context
    }

    static func delivery(_ data: WatchValue) -> [String] {
        let sends = data["sends"].array
        guard !sends.isEmpty else { return [] }
        return sends.map { send in
            let state = mediaTitle(send.text("delivery_state") ?? "Recorded")
            let dest = send.text("task_key", "task_id") ?? "Linked ticket"
            let acknowledgment = send["acknowledged_at"].string == nil ? "No acknowledgement reported" : "Acknowledged"
            return "\(dest) · \(state) · \(acknowledgment)"
        }
    }
}

extension RoundRecords {
    var context: [String] {
        let pinned = header["context_sources"].array.compactMap { $0.text("body", "title") }
        let changes = header["attention_sources"].array.compactMap { $0.text("body", "title") }
        let approval = header["project_context_approval"].text("body").map { [$0] } ?? []
        return approval + pinned + changes.map { "Changed · " + $0 }
    }

    var blockers: [String] {
        guard state == "open" else { return [] }
        var lines = attention ? ["Resolve the context changes first."] : []
        if closure == nil { lines.append("Closure checks unavailable.") }
        for key in ["pending", "stale", "missing_follow_up"] {
            if let count = header["closure_readiness"][key].integer, count > 0 {
                lines.append("\(mediaTitle(key)) · \(count)")
            }
        }
        if closure?.isBlocked == true && lines.isEmpty { lines.append("Pending decisions or follow-up.") }
        for blocker in header["closure_readiness_blockers"].array {
            if let match = rows.first(where: { $0.id.opaqueID == blocker["item_id"].string.opaqueID }) {
                lines.append(match.label + " · " + mediaTitle(blocker.text("kind") ?? "Pending"))
            }
        }
        return lines
    }
}
