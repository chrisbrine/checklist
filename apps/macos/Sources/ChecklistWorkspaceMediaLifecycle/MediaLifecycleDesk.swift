import AppKit
import ChecklistMedia
import ChecklistOwner
import ChecklistTransport
import ChecklistWorkspaceAdminHost

@MainActor package final class MediaLifecycleDesk: AdminDesk {
    package let area = AdminArea.rounds
    package var projectID: String? { api.project }
    package var authorized: Bool { access() }
    private let api: MediaClient
    private let round: String
    package var place: MediaLifecyclePlace?
    private let access: @MainActor () -> Bool
    private let changed: @MainActor () -> Void
    private var visit: RoundVisit?
    private var working = false
    var confirm: (@MainActor (String, String) -> Bool)?
    private(set) var alert: NSAlert?

    package init(client: ChecklistClient, project: String, round: String,
                 authorized: @escaping @MainActor () -> Bool, changed: @escaping @MainActor () -> Void) {
        api = MediaClient(client: client, project: project)
        self.round = round
        access = authorized
        self.changed = changed
    }

    package func read() async throws -> AdminSnapshot {
        if visit == nil {
            visit = RoundVisit(api: api, round: round, place: place, access: access)
        }
        return try await use { try await $0.read() }
    }

    package func draft(_ name: String, values: [String: String]) async throws -> AdminSnapshot {
        try await use { try await $0.edit(name, values: values) }
    }

    package func propose(_ name: String) async throws -> AdminSnapshot {
        try await use { current in
            let reply = try await current.perform(name, confirm: confirm ?? showConfirmation)
            try await current.validate()
            if current.didChange {
                MediaRoundDesk.of(api.client, .init(api.project, round)).follow()
                changed()
            }
            return reply
        }
    }

    package func end() {
        visit?.active = false
        visit = nil
        guard let alert else { return }
        self.alert = nil
        alert.informativeText = ""
        let scroll = alert.accessoryView as? NSScrollView
        (scroll?.documentView as? NSTextView)?.string = ""
        if NSApp.modalWindow === alert.window { NSApp.abortModal() }
        alert.window.orderOut(nil)
    }

    private func use(_ action: (RoundVisit) async throws -> AdminSnapshot) async throws -> AdminSnapshot {
        guard authorized else { end(); throw ClientError.revoked }
        guard let current = visit, !working else { throw ClientError.stale }
        working = true
        defer { working = false }
        current.didChange = false
        do {
            try await current.validate()
            let reply = try await action(current)
            try await current.validate()
            return reply
        } catch {
            guard current.active, authorized, WatchIssue(error) != .denied, !Task.isCancelled else {
                if visit === current { end() }
                throw error
            }
            try await current.validate()
            return try current.refuse(error)
        }
    }

    private func showConfirmation(_ title: String, _ detail: String) -> Bool {
        let alert = NSAlert()
        alert.messageText = title
        alert.alertStyle = .warning
        if detail.count > 500 || detail.split(separator: "\n").count > 10 {
            let scroll = NSTextView.scrollableTextView()
            scroll.frame = NSRect(x: 0, y: 0, width: 440, height: 240)
            guard let text = scroll.documentView as? NSTextView else { return false }
            text.isEditable = false
            text.string = detail
            alert.accessoryView = scroll
        } else {
            alert.informativeText = detail
        }
        alert.addButton(withTitle: "Go back").keyEquivalent = "\r"
        alert.addButton(withTitle: "Confirm").keyEquivalent = ""
        self.alert = alert
        defer { self.alert = nil }
        return alert.runModal() == .alertSecondButtonReturn && self.alert === alert && authorized
    }
}

@MainActor final class RoundVisit {
    let api: MediaClient
    let round: String
    let place: MediaLifecyclePlace?
    let access: @MainActor () -> Bool
    let target = UUID().uuidString
    var active = true
    var scope: InstallationScope?
    var didChange = false
    var records: RoundRecords?
    var form = RoundForm()
    var controls = RoundControls()
    var preview: RoundIntent?
    var receipt: [String] = []
    var operation: WatchValue?
    var pending = false
    var deleted = false
    var showedDelivery = false

    init(api: MediaClient, round: String, place: MediaLifecyclePlace?, access: @escaping @MainActor () -> Bool) {
        self.api = api
        self.round = round
        self.place = place
        self.access = access
    }

    func validate() async throws {
        try Task.checkCancellation()
        guard active, access() else { throw ClientError.revoked }
        let actual = try await api.client.currentProjectScope(api.project)
        try Task.checkCancellation()
        guard active, access(), scope == nil || scope == actual else { throw ClientError.revoked }
        scope = actual
    }

    func read() async throws -> AdminSnapshot {
        controls = RoundControls()
        let recovery = try await recover()
        if recovery == .receipt { return try snapshot(pending ? .pending : .recorded) }
        if deleted { return try await deletionReceipt() }
        let latest = try await RoundRecords.fetch(api, round: round, search: records?.search)
        try await validate()
        if records != latest || recovery == .absent {
            let saved = try await loadNotes()
            form = RoundForm()
            form.values = saved
            form["section"] = place?.section ?? ""
            preview = nil
        }
        records = latest
        if let id = try await savedOperation() { try await showOperation(id) }
        if latest.state != "open", place == .send_result, !showedDelivery {
            receipt = Self.delivery(latest.header["last_result_sent"])
            if receipt.isEmpty { receipt = ["No delivery recorded."] }
            showedDelivery = true
        }
        if recovery == .absent {
            return try snapshot(.stale, "The server never received this change. Review the round before trying again.")
        }
        return try snapshot()
    }

    func edit(_ name: String, values: [String: String]) async throws -> AdminSnapshot {
        guard let limits = controls.drafts[name], limits.count == values.count,
              limits.allSatisfy({ (values[$0.key]?.utf8.count ?? Int.max) <= $0.value })
        else { throw ClientError.invalidRequest }
        return try await apply(name, values: values, pagingOnly: limits.count == 1)
    }

    private func apply(_ name: String, values: [String: String], pagingOnly: Bool) async throws -> AdminSnapshot {
        if name == "back" { return try await back() }
        if name == "navigate", let move = values["move"] { try form.move(move) }
        if pagingOnly { return try snapshot() }
        guard var shown = records else { throw ClientError.stale }
        try form.accept(values, records: shown)
        try await saveNotes()
        switch name {
        case "find_tickets":
            try await shown.find(api, search: form["query"])
            form.seen = form.seen.filter { !$0.key.hasPrefix("tickets-") }
            form.ticketNonce = String(UUID().uuidString.prefix(10))
            form["ticket"] = ""
            form.pages["tickets"] = 0
            records = shown
        case "preview_group": preview = try await group(shown)
        case "preview_rework": preview = try await rework(shown)
        case "load_operation": try await showOperation(form.required("operation"))
        default: break
        }
        return try snapshot(.saved)
    }

    func refuse(_ error: any Error) throws -> AdminSnapshot {
        if case ClientError.invalidRequest = error { return try snapshot(.refused, "Check the selection and required fields.") }
        if pending { return try snapshot(.pending, "The outcome is uncertain. Check the original receipt.") }
        controls = RoundControls()
        return try AdminSnapshot(display: RoundDisplay(title: ""), status: .stale, message: "Refresh the round before continuing.")
    }

    private func back() async throws -> AdminSnapshot {
        if preview != nil {
            preview = nil
            return try snapshot()
        }
        if operation != nil { try await rememberOperation(nil) }
        operation = nil
        receipt = []
        return try await read()
    }
}
