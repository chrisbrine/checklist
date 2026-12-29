import ChecklistOwner
import ChecklistTransport
import Foundation

struct DesktopAlertDirtyTracker: Sendable {
    struct Snapshot: Sendable {
        let installation: String
        let categories: DesktopAlertCategories
        let generations: [Int: UInt64]
    }

    private static let allRawValues = [
        DesktopAlertCategories.requests.rawValue,
        DesktopAlertCategories.media.rawValue,
        DesktopAlertCategories.tickets.rawValue,
    ]

    private(set) var installation: String?
    private(set) var buckets: [Int: [DesktopAlertSignal]] = [:]
    private(set) var dirty: DesktopAlertCategories = .all
    private var generations: [Int: UInt64] = [:]

    var hasDirty: Bool { !dirty.isEmpty }
    var hasState: Bool { installation != nil || !buckets.isEmpty || dirty != .all }
    var signals: [DesktopAlertSignal] { Self.allRawValues.flatMap { buckets[$0] ?? [] } }

    mutating func reset() {
        installation = nil
        buckets = [:]
        dirty = .all
        generations = [:]
    }

    mutating func markDirty(changes: [ResourceInvalidation], isBootstrap: Bool) {
        if isBootstrap || changes.isEmpty {
            markCategories(.all)
            return
        }
        var added: DesktopAlertCategories = []
        for change in changes { added.formUnion(ProjectionInvalidationRules.desktopAlertCategories(for: change)) }
        markCategories(added)
    }

    mutating func revoke(project: String) {
        for key in buckets.keys { buckets[key]?.removeAll { $0.project == project } }
    }

    mutating func beginFetch(for installation: String) -> Snapshot {
        if self.installation != installation || buckets.count < 3 { markCategories(.all) }
        let needed = dirty
        let gens = Self.allRawValues.reduce(into: [Int: UInt64]()) { acc, raw in
            if needed.contains(DesktopAlertCategories(rawValue: raw)) { acc[raw] = generations[raw] ?? 0 }
        }
        return Snapshot(installation: installation, categories: needed, generations: gens)
    }

    mutating func commit(_ fetched: [Int: [DesktopAlertSignal]], for snapshot: Snapshot) {
        if installation != snapshot.installation {
            installation = snapshot.installation
            buckets = [:]
            let missing = DesktopAlertCategories.all.subtracting(snapshot.categories)
            if !missing.isEmpty { markCategories(missing) }
        }
        for (bucket, signals) in fetched { buckets[bucket] = signals }
        for (raw, gen) in snapshot.generations where (generations[raw] ?? 0) == gen {
            if fetched[raw] != nil { dirty.remove(DesktopAlertCategories(rawValue: raw)) }
        }
    }

    private mutating func markCategories(_ categories: DesktopAlertCategories) {
        guard !categories.isEmpty else { return }
        dirty.formUnion(categories)
        for raw in Self.allRawValues where categories.contains(DesktopAlertCategories(rawValue: raw)) {
            generations[raw, default: 0] &+= 1
        }
    }
}

extension DesktopAlertDelivery {
    public func reconcile(using client: ChecklistClient, changes: [ResourceInvalidation] = []) async throws {
        alertTracker.markDirty(changes: changes, isBootstrap: changes.isEmpty)
        try await reconcileDirty(using: client)
    }

    package func reconcileDirty(using client: ChecklistClient) async throws {
        let scope = try await client.currentScope()
        let installation = scope.alertKey
        guard preferences.enabled else { clearIfNeeded(); return }
        let snapshot = alertTracker.beginFetch(for: installation)
        if !snapshot.categories.isEmpty {
            let fetched = try await AlertProjection.fetch(
                StorageClient(client, namespace: alertNamespace), categories: snapshot.categories
            )
            try Task.checkCancellation()
            guard try await client.currentScope() == scope else { throw ClientError.stale }
            alertTracker.commit(fetched, for: snapshot)
        }
        try Task.checkCancellation()
        guard try await client.currentScope() == scope else { throw ClientError.stale }
        await update(alertTracker.signals + deliveryIssues(in: scope),
                     installation: installation, preferencesInstallation: scope.serverID)
    }

    public func refreshDeliveryIssues(using client: ChecklistClient, project: String, ticket: String, note: String) async throws {
        guard preferences.enabled else { return }
        let scope = try await client.currentProjectScope(project)
        guard needsLegacyDeliveryRead(in: scope) else { return }
        let installation = scope.alertKey
        let reader = StorageClient(client)
        let path = ["v1", "projects", project, "messages", note, "deliveries"]
        let data: WatchValue
        do { data = try await reader.read(path, project: project, fields: ["task_id": ticket]) }
        catch let error as ClientError where error.isUnavailableProjection { return }
        try Task.checkCancellation()
        guard try await client.currentProjectScope(project) == scope else { throw ClientError.stale }
        let target = StorageLink.note(project: project, ticket: ticket, id: note)
        let fresh = AlertProjection.deliveryIssues(data, target: target)
        replaceLegacyIssues(for: target, with: fresh, scope: scope)
        await update(assigned(for: installation) + deliveryIssues(in: scope),
                     installation: installation, preferencesInstallation: scope.serverID)
    }
}

enum AlertProjection {
    /// Every record that can alert the owner now. A failed request or ticket list fails the whole read.
    static func assigned(_ client: StorageClient) async throws -> [DesktopAlertSignal] {
        let buckets = try await fetch(client, categories: .all)
        return (buckets[DesktopAlertCategories.requests.rawValue] ?? [])
            + (buckets[DesktopAlertCategories.media.rawValue] ?? [])
            + (buckets[DesktopAlertCategories.tickets.rawValue] ?? [])
    }

    static func fetch(_ client: StorageClient, categories: DesktopAlertCategories) async throws -> [Int: [DesktopAlertSignal]] {
        async let inbox: [DesktopAlertSignal]? = categories.contains(.requests) ? requests(client) : nil
        async let takes: [DesktopAlertSignal]? = categories.contains(.media) ? media(client) : nil
        async let owned: [DesktopAlertSignal]? = categories.contains(.tickets) ? tickets(client) : nil
        var result: [Int: [DesktopAlertSignal]] = [:]
        if let inbox = try await inbox { result[DesktopAlertCategories.requests.rawValue] = inbox }
        if let takes = try await takes { result[DesktopAlertCategories.media.rawValue] = takes }
        if let owned = try await owned { result[DesktopAlertCategories.tickets.rawValue] = owned }
        return result
    }

    /// An older server refuses this query as INVALID_INPUT, or has no such route. Then no media alert is current, so
    /// shown ones go away. That server returns waiting takes in the request list instead, and their alerts stay.
    /// Any other failure, also another 400, fails the read and leaves every shown alert in place.
    private static func media(_ client: StorageClient) async throws -> [DesktopAlertSignal] {
        do { return try await requests(client, kind: "media") }
        catch ClientError.refused(400, "INVALID_INPUT") { return [] }
        catch let error as ClientError where error.isUnavailableProjection { return [] }
    }

    static func requests(_ client: StorageClient, kind: String? = nil) async throws -> [DesktopAlertSignal] {
        try await pages { cursor in
            var fields = ["surface": "requests", "owner_inbox_status": "open", "limit": "50"]
            fields["owner_inbox_kind"] = kind
            fields["cursor"] = cursor
            let data = try await client.read(["v1", "workspace"], fields: fields, reusable: true)["owner_inbox"]
            return (data["rows"].array.compactMap(request), data["next_cursor"].string)
        }
    }

    static func tickets(_ client: StorageClient) async throws -> [DesktopAlertSignal] {
        // The server takes a filter only as canonical JSON, with its names in order. It refuses any other text with 400.
        let json = #"{"view":{"group_by":"status","order_by":"manual","planned_assignee":"human","status_filter":"all","surface":"tickets","tag_filter":"all"}}"#
        let filter = Data(json.utf8).base64URL
        return try await pages { cursor in
            var fields = ["filter": filter, "limit": "25"]
            fields["cursor"] = cursor
            let data = try await client.read(["v1", "tickets"], fields: fields, reusable: true)["tickets_page"]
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
        case "request": target = .needsYou(project: project, request: id, review: nil)
        case "review":
            guard let request = row["request_id"].string else { return nil }
            target = .needsYou(project: project, request: request, review: id)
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
        return data["deliveries"].array.compactMap { row in deliveryIssue(row, project: project, ticket: ticket, note: id) }
    }

    private static func deliveryIssue(_ row: WatchValue, project: String, ticket: String, note: String) -> DesktopAlertSignal? {
        guard row["project_id"].string.opaqueID == project.opaqueID, row["message_id"].string.opaqueID == note.opaqueID,
              !["acknowledged", "addressed"].contains(row["state"].string ?? ""), row["acknowledged_at"] == .null,
              let id = row["id"].string, let generation = row["recipient_authorization_generation"].string,
              let address = DeliveryAlertAddress(project: project.opaqueID, ticket: ticket.opaqueID, message: note.opaqueID,
                                                 delivery: id.opaqueID, generation: generation.opaqueID) else { return nil }
        let outcome = row["route_receipt"]["result"].string ?? row["external_outcome"].string ?? row["push_state"].string
        guard let outcome else { return nil }
        return address.signal(outcome == "delivery_uncertain" ? "uncertain" : outcome)
    }
}
