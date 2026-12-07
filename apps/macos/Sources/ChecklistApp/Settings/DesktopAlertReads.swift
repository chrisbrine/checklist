import ChecklistOwner
import ChecklistTransport
import Foundation

extension DesktopAlertDelivery {
    public func reconcile(using client: ChecklistClient) async throws {
        let scope = try await client.currentScope()
        let installation = scope.serverID + ":" + scope.incarnation
        guard preferences.enabled else { clear(); return }
        let reader = StorageClient(client)
        async let inbox = AlertProjection.requests(reader)
        async let tickets = AlertProjection.tickets(reader)
        let assigned = try await inbox + tickets
        try Task.checkCancellation()
        guard try await client.currentScope() == scope else { throw ClientError.stale }
        let previous = signals(for: installation).filter { $0.kind == .deliveryIssue }
        await update(assigned + previous, installation: installation, preferencesInstallation: scope.serverID)
    }

    public func refreshDeliveryIssues(using client: ChecklistClient, project: String, ticket: String, note: String) async throws {
        guard preferences.enabled else { return }
        let scope = try await client.currentScope()
        let installation = scope.serverID + ":" + scope.incarnation
        let reader = StorageClient(client)
        let path = ["v1", "projects", project, "messages", note, "deliveries"]
        let data = try await reader.read(path, project: project, fields: ["task_id": ticket])
        try Task.checkCancellation()
        guard try await client.currentScope() == scope else { throw ClientError.stale }
        let target = StorageLink.note(project: project, ticket: ticket, id: note)
        let fresh = AlertProjection.deliveryIssues(data, target: target)
        let retained = signals(for: installation).filter { $0.kind != .deliveryIssue || $0.target != target }
        await update(retained + fresh, installation: installation, preferencesInstallation: scope.serverID)
    }
}

enum AlertProjection {
    static func requests(_ client: StorageClient) async throws -> [DesktopAlertSignal] {
        try await pages { cursor in
            var fields = ["surface": "requests", "owner_inbox_status": "open", "limit": "50"]
            fields["cursor"] = cursor
            let data = try await client.read(["v1", "workspace"], fields: fields)["owner_inbox"]
            return (data["rows"].array.compactMap(request), data["next_cursor"].string)
        }
    }

    static func tickets(_ client: StorageClient) async throws -> [DesktopAlertSignal] {
        let json = #"{"view":{"surface":"tickets","status_filter":"all","tag_filter":"all","group_by":"status","order_by":"manual","planned_assignee":"human"}}"#
        let filter = Data(json.utf8).base64EncodedString()
            .replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")
        return try await pages { cursor in
            var fields = ["filter": filter, "limit": "25"]
            fields["cursor"] = cursor
            let data = try await client.read(["v1", "tickets"], fields: fields)["tickets_page"]
            return (data["tasks"].array.compactMap(ticket), data["next_cursor"].string)
        }
    }

    private static func pages(
        _ read: (String?) async throws -> ([DesktopAlertSignal], String?)
    ) async throws -> [DesktopAlertSignal] {
        var entries: [DesktopAlertSignal] = []
        var next: String?
        var cursors: Set<String> = []
        repeat {
            try Task.checkCancellation()
            let (page, cursor) = try await read(next)
            entries += page
            next = cursor
            if let cursor, !cursors.insert(cursor).inserted { throw ClientError.invalidResponse }
        } while next != nil
        return entries
    }

    static func request(_ row: WatchValue) -> DesktopAlertSignal? {
        guard row["status"].string == "open", let project = row["project_id"].string,
              let id = row["id"].string else { return nil }
        let target: StorageLink
        switch row["kind"].string {
        case "request": target = .request(project: project, id: id)
        case "review":
            guard row["request_id"].string != nil else { return nil }
            target = .ownerInbox(project: project, kind: "review", id: id)
        case "approval", "media":
            guard let kind = row["kind"].string else { return nil }
            target = .ownerInbox(project: project, kind: kind, id: id)
        default: return nil
        }
        return DesktopAlertSignal(id: (row["kind"].string ?? "request") + ":" + id, project: project, revision: row["revision"].display ?? "open",
                                  kind: .needsYou, target: target)
    }

    static func ticket(_ row: WatchValue) -> DesktopAlertSignal? {
        let category = row["status_category"].string?.lowercased()
        guard !["done", "completed", "canceled", "cancelled"].contains(category ?? ""),
              row["archived"].bool != true, row["trashed"].bool != true,
              let project = row["project_id"].string, let id = row["id"].string else { return nil }
        return DesktopAlertSignal(id: "ticket:" + id, project: project, revision: "owner-assignment",
                                  kind: .needsYou, target: .ticket(project: project, id: id))
    }

    static func deliveryIssues(_ data: WatchValue, target: StorageLink) -> [DesktopAlertSignal] {
        guard case .note(let project, let ticket, let id) = target,
              data["task_id"].string.opaqueID == ticket.opaqueID, data["message_id"].string.opaqueID == id.opaqueID else { return [] }
        return data["deliveries"].array.compactMap { row in deliveryIssue(row, project: project, target: target) }
    }

    private static func deliveryIssue(_ row: WatchValue, project: String, target: StorageLink) -> DesktopAlertSignal? {
        guard row["project_id"].string.opaqueID == project.opaqueID, row["state"].string != "acknowledged",
              let id = row["id"].string else { return nil }
        let outcome = row["route_receipt"]["result"].string ?? row["external_outcome"].string ?? row["push_state"].string
        guard let outcome, ["unavailable", "failed", "delivery_uncertain", "uncertain", "held_for_approval"].contains(outcome) else { return nil }
        return DesktopAlertSignal(id: id, project: project, revision: outcome,
                                  kind: .deliveryIssue, target: target)
    }
}
