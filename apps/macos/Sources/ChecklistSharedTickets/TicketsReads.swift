import ChecklistSharedWeb
import Foundation

/// All reads, reply field names, cursor names, and change families for the shared Tickets, Epics and Triages surface.
package enum TicketsReads {
    package static let cursorNames = ["next_cursor": "cursor", "more_members": "members"]

    package static let routes: [PageRoute] = {
        let list: [String: PageRule] = ["limit": .number(1...50), "cursor": .cursor]
        let ticketList: [String: PageRule] = list.merging([
            "text": .text(4_000), "filter": .code(16_384), "ids": .text(16_384), "facets": .words(["none"]),
        ]) { $1 }
        let project = "projects/{project}", ticket = project + "/tickets/{id}", triage = project + "/triages/{id}"
        return [
            PageRoute("tickets", query: ticketList),
            PageRoute(project + "/tickets", query: ticketList),
            PageRoute("projects", query: ["state": .words(["archived"]), "cursor": .cursor], required: ["state"]),
            PageRoute(project, query: ["more": .words(["1"])]),
            PageRoute(project + "/policy"),
            PageRoute(project + "/taxonomy"),
            PageRoute(project + "/triages", query: list.merging([
                "triage_id": .id, "state": .words(["current", "past", "all"]), "text": .text(4_000),
            ]) { $1 }),
            PageRoute(triage + "/stays", query: list.merging(["state": .words(["current", "past"])]) { $1 }),
            PageRoute(triage + "/batches", query: list),
            PageRoute(project + "/batches/{id}", query: ["members": .cursor]),
            PageRoute(project + "/epics", query: list.merging([
                "epic_id": .id, "text": .text(4_000), "archived": .words(["true", "false"]),
            ]) { $1 }),
            PageRoute(project + "/history", query: list.merging([
                "task_id": .id, "triage_id": .id, "kind": .words(["event", "message"]),
            ]) { $1 }),
            PageRoute(ticket),
            PageRoute(ticket + "/relations", query: list),
            PageRoute(ticket + "/attempts", query: list),
            PageRoute(ticket + "/review", query: list),
            PageRoute(ticket + "/attachments", query: list.merging(["more": .words(["1"])]) { $1 }),
            PageRoute(ticket + "/requests", query: list),
            PageRoute(ticket + "/health"),
            PageRoute(ticket + "/earlier-files", query: list),
            PageRoute(ticket + "/sources", query: list),
            PageRoute(ticket + "/submissions", query: list),
            PageRoute(ticket + "/submissions/{id}"),
            PageRoute(project + "/messages/{id}"),
            PageRoute(project + "/messages/{id}/deliveries", query: list),
            PageRoute("agents", query: list.merging([
                "project_id": .project, "machine_id": .id, "include_ended": .words(["true", "false"]),
            ]) { $1 }, required: ["project_id"]),
        ]
    }()

    /// Cross-field checks that `PageRoute` alone cannot express.
    package static func accepts(_ address: PageAddress) -> Bool {
        if address.path == ["tickets"] || (address.path.count == 3 && address.path[0] == "projects" && address.path[2] == "tickets") {
            return acceptsTicketsQuery(address.query)
        }
        if address.path.count == 3 && address.path[0] == "projects" && address.path[2] == "history" {
            let hasTask = address.query["task_id"] != nil
            let hasTriage = address.query["triage_id"] != nil
            return hasTask != hasTriage
        }
        return true
    }

    private static func acceptsTicketsQuery(_ query: [String: String]) -> Bool {
        if query["ids"] != nil && query["cursor"] != nil { return false }
        if let rawIDs = query["ids"], !validTicketIDs(rawIDs) { return false }
        if let rawFilter = query["filter"], !validTicketFilter(rawFilter) { return false }
        return true
    }

    private static func validTicketIDs(_ raw: String) -> Bool {
        let parts = raw.split(separator: ",", omittingEmptySubsequences: false).map(String.init)
        guard !parts.isEmpty, parts.count <= 50, Set(parts).count == parts.count else { return false }
        return parts.allSatisfy { !$0.isEmpty && $0.utf8.count <= 512 && !$0.unicodeScalars.contains { $0.properties.generalCategory == .control } }
    }

    private static func validTicketFilter(_ encoded: String) -> Bool {
        guard let bytes = decodeBase64URL(encoded),
              let object = try? JSONSerialization.jsonObject(with: bytes) as? [String: Any],
              object.count == 1,
              let view = object["view"] as? [String: Any],
              let surface = view["surface"] as? String else { return false }
        return ["tickets", "archived", "trash"].contains(surface) && validSourceFilter(view)
    }

    /// Saved views and live list reads use the same provider slug and state contract.
    static func validSourceFilter(_ fields: [String: Any]) -> Bool {
        guard let raw = fields["source_provider"] else { return fields["external_state"] == nil }
        guard let provider = raw as? String, provider.utf8.count <= 64,
              provider.wholeMatch(of: /[a-z0-9][a-z0-9_-]*/) != nil else { return false }
        guard let value = fields["external_state"] else { return true }
        guard provider != "none", let state = value as? String else { return false }
        return ["open", "closed", "update_failed"].contains(state)
    }

    private static func decodeBase64URL(_ text: String) -> Data? {
        guard !text.isEmpty, text.count % 4 != 1 else { return nil }
        var standard = text.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
        let remainder = standard.count % 4
        if remainder > 0 { standard += String(repeating: "=", count: 4 - remainder) }
        return Data(base64Encoded: standard)
    }

    /// Closed allowlist of every field name permitted in server replies. Never includes bare `key` or any secret/path field.
    package static let fields: Set<String> = [
        // Envelopes and paging
        "schema_version", "project_id", "parent_id", "rows", "has_more", "next_cursor", "item",
        "tickets_page", "units", "counts", "facets", "triage",
        // Parent-qualified display keys only
        "ticket.key", "summary.key", "triage.key", "rows.key", "item.key",
        "other.key", "canonical.key", "waits_for.key", "related.key",
        // Ticket summary and list facets
        "id", "title", "revision", "status_id", "status_name", "status_category", "kind", "readiness",
        "priority", "epic_id", "triage_id", "planned_assignee", "actual_assignee", "waiting_for_resource",
        "active_progress", "active_progress_truncated", "tags", "archived", "updated_at", "order", "source",
        "trashed", "status_reason", "waits_for", "waits_count", "waits_ids", "waits_more", "request_count",
        "file_count", "entered_at", "created_at", "planned_kind", "quiet_after",
        "name", "color", "ticket", "scoped", "matched", "categories", "category", "count", "statuses",
        "epics", "triages", "sources", "sort_order", "retired", "provider_id", "provider_name", "short_ref",
        "external_key", "normalized_state", "state_label", "url", "visibility", "observed_at", "more_count",
        "update_failed",
        // Ticket detail, step, acceptance, evidence, integrations
        "summary", "brief", "acceptance", "text", "evidence", "manifest_id", "sha256", "acceptance_revision",
        "step", "earlier_keys", "pending_rules", "requirements", "reject_bar", "required_evidence", "policy_revision",
        "as_of", "known", "owner_requests",
        "first_request_id", "life", "closed_as", "ended_at", "has_brief", "canonical", "holder",
        "owner_can_start", "release_hold", "gates", "can_complete", "can_pick_up", "is_owner", "phase",
        "last_sign_at", "waiting", "progress", "required", "open", "passed", "failed",
        "external_refs", "providers", "host", "relation", "planned", "last_receipt", "latest_activity_summary",
        "events", "users", "last_seen_at", "comments", "reactions", "on_done_text", "on_cancel_text",
        "state", "at", "reason_code", "display_name", "item_noun", "scope_noun", "singular", "plural",
        "mode", "default_host", "host_allowlist_templates",
        // Project, policy, taxonomy
        "selector", "pinned_decisions", "icon", "object_id", "version", "default_view", "group_by", "order_by",
        "rules", "routing_preset", "allowed_providers", "roles", "review_batch_policy", "role", "preferred_provider",
        // Epics, Triages, stays, batches
        "purpose", "status_state", "member_count", "orchestrator", "provider", "current", "status_counts",
        "matched_counts", "orchestration", "connection", "started_at", "joined_at", "join_reason", "exited_at",
        "exit_reason", "actor", "submitted_at", "finished_at", "reason", "members", "more_members", "dispatch",
        "disposition", "facts", "verdict", "value", "completed_count", "status", "ticket_count",
        // History, notes, deliveries
        "task_id", "event", "origin", "occurred_at", "text_preview", "truncated", "delivery_state",
        "action_requested", "expected_response_state", "rich", "revision_state", "is_own", "related",
        "parent", "author", "reply_state", "content_json", "content_verified", "revisions", "more_revisions",
        "files", "request_id", "message_id", "recipient", "queued_at", "acknowledged_at", "addressed_at",
        "waived_at", "steps",
        // Relations, attempts, reviews, attachments, earlier files
        "source_id", "target_id", "target_key", "other", "satisfied", "checkpoint", "outcome",
        "parent_attempt_id", "last_checkpoint_at", "is_current", "quiet_since", "gate", "verdict_id",
        "reviewer", "rationale", "report", "decided_at", "submission_id", "parent_gate", "severity",
        "resolution", "waived_reason", "media_type", "preview_available", "preview", "availability",
        "size", "description", "kept", "cleaned_at", "is_reference", "added_at", "unlinked_at", "can_restore",
        // Requests, health, submissions, sources, agents
        "form_revision", "round_id", "task_key", "requester", "withheld", "blocking", "warnings", "wait",
        "wait_due_at", "check_open", "conversations", "label", "lifecycle", "observation", "check_count",
        "has_playtest", "decision", "checks", "measures", "playtest", "attachment_id", "result", "detail",
        "unit", "before", "after", "limit", "scenario", "build", "platform", "machine_id",
    ]

    /// Archived projects are not in the scope of the page. The sidebar of the app lists them.
    package static let unused: Set<String> = ["projects"]

    private static let allClasses = ["projects", "tickets", "triages", "epics", "policy", "taxonomy", "history", "agents"]
    private static let ticketOnly = ["tickets"]
    private static let taskClasses = ["tickets", "triages", "epics", "history"]
    private static let families: [String: [String]] = [
        "task": taskClasses, "ticket": taskClasses, "import_receipt": taskClasses,
        "request": ["tickets", "needs_you"], "human_request": ["tickets", "needs_you"],
        "attachment": ticketOnly, "object": ticketOnly, "relation": ticketOnly, "attempt": ticketOnly,
        "review": ticketOnly, "review_request": ticketOnly, "finding": ticketOnly, "manifest": ticketOnly,
        "integration": ticketOnly,
        "batch": ["triages", "tickets"],
        "triage": ["tickets", "triages", "epics"], "group": ["tickets", "triages", "epics"],
        "epic": ["tickets", "epics"],
        "status": ["tickets", "triages", "taxonomy"], "tag": ["tickets", "triages", "taxonomy"],
        "taxonomy": ["tickets", "triages", "taxonomy"],
        "policy": ["policy", "tickets"],
        "project": ["projects", "policy", "tickets"], "project_settings": ["projects", "policy", "tickets"],
        "message": ["history"], "delivery": ["history"],
        "session": ["agents", "tickets"],
        "agent": [], "backup": [], "backup_generation": [], "browser_reader": [],
        "conversation": [], "direction": [], "machine": [], "orchestrator": [],
        "restore": [], "workspace": [],
    ]

    /// Shared change-family rule matching `Tests/Shared/change-families.json`.
    /// Unknown families invalidate all ticket projections so a newer server never leaves the page stale.
    package static func classes(_ family: String?, kind: String) -> [String] {
        if family?.hasPrefix("media_") == true { return [] }
        return families[family ?? kind] ?? allClasses
    }
}
