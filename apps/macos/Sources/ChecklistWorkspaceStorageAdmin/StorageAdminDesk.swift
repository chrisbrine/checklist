import ChecklistPreferences
import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation

/// Each mount, including a retry after disconnection, gets a separate lifetime.
@MainActor
package final class StorageAdminDesk: AdminDesk {
    package let area = AdminArea.storage
    package let projectID: String?
    private(set) var cleanupTicket: String?
    package var cleanupChanged: (@MainActor () -> Void)?
    private let client: ChecklistClient
    private let projects: [StorageProject]
    private let access: @MainActor () -> Bool
    private let open: @MainActor (StorageLink) -> Void
    var dialogs = StorageDialogs()
    private var visit: StorageVisit?
    private var busy = false

    package init(client: ChecklistClient, projects: [StorageProject], projectID: String? = nil,
                 authorized: @escaping @MainActor () -> Bool, open: @escaping @MainActor (StorageLink) -> Void) {
        self.client = client
        self.projects = projects
        self.projectID = projectID
        self.access = authorized
        self.open = open
    }

    package convenience init(client: ChecklistClient, projects: [StorageProject], ticket: (project: String, id: String),
                             authorized: @escaping @MainActor () -> Bool, open: @escaping @MainActor (StorageLink) -> Void) {
        self.init(client: client, projects: projects, projectID: ticket.project, authorized: authorized, open: open)
        cleanupTicket = ticket.id
    }

    package var authorized: Bool {
        access() && (projectID == nil || projects.contains { !$0.archived && $0.id.opaqueID == projectID.opaqueID })
    }

    package func read() async throws -> AdminSnapshot {
        if visit == nil {
            visit = StorageVisit(owner: self, client: client, projects: projects, dialogs: dialogs, open: open)
        }
        return try await run { try await $0.reload() }
    }

    package func draft(_ name: String, values: [String: String]) async throws -> AdminSnapshot {
        try await run { try await $0.draft(name, values: values) }
    }

    package func propose(_ name: String) async throws -> AdminSnapshot {
        try await run { try await $0.propose(name) }
    }

    package func end() {
        visit = nil
    }

    func isCurrent(_ candidate: StorageVisit) -> Bool { visit === candidate && authorized }

    private func run(_ operation: (StorageVisit) async throws -> AdminSnapshot) async throws -> AdminSnapshot {
        guard authorized else { end(); throw ClientError.revoked }
        guard let visit, !busy else { throw ClientError.stale }
        busy = true
        defer { busy = false }
        do {
            let snapshot = try await operation(visit)
            try await visit.validate()
            return snapshot
        } catch {
            guard isCurrent(visit), WatchIssue(error) != .denied, !Task.isCancelled else {
                if self.visit === visit { end() }
                throw error
            }
            try await visit.validate()
            if let current = try await visit.leaveObsoleteWait() { return current }
            return try visit.refuse(error)
        }
    }
}

@MainActor
final class StorageVisit {
    weak var owner: StorageAdminDesk?
    let client: ChecklistClient
    let storage: StorageClient
    let projects: [StorageProject]
    let dialogs: StorageDialogs
    let open: @MainActor (StorageLink) -> Void
    var scope: InstallationScope?
    var page = StoragePage("Storage and backups", .init(title: "Loading"))
    var health: StorageStatus?
    var retention: WatchValue = .null
    var project: StorageProject?
    var settings: ProjectStorageSnapshot?
    var plan: BackupPlan?
    var backup: BackupRow?
    var detail: WatchValue = .null
    var restore: BackupRestorePreview?
    var orphans: [WatchValue] = []
    var missing: MissingStorageSelection?
    var ticket: WatchValue = .null
    var job: WatchValue = .null
    var pending: StoragePending?
    var editors: [DraftScope: StorageEditor] = [:]
    var receipt: StorageGroup?
    var export: StorageExport?
    var screen = StorageScreen.home
    var history: [(StorageScreen, Int)] = []

    init(owner: StorageAdminDesk, client: ChecklistClient, projects: [StorageProject],
         dialogs: StorageDialogs, open: @escaping @MainActor (StorageLink) -> Void) {
        self.owner = owner
        self.client = client
        self.storage = StorageClient(client)
        self.projects = projects
        self.dialogs = dialogs
        self.open = open
    }

    func requireAccess() throws {
        try Task.checkCancellation()
        guard owner?.isCurrent(self) == true else { throw ClientError.revoked }
    }

    func validate(_ id: String? = nil) async throws {
        try requireAccess()
        let actual = try await storage.scope(project: id ?? project?.id ?? owner?.projectID)
        try requireAccess()
        guard let scope, actual == scope else { throw ClientError.revoked }
    }

    func reload() async throws -> AdminSnapshot {
        try requireAccess()
        if scope == nil {
            scope = try await storage.scope(project: owner?.projectID)
            screen = try initialScreen()
        }
        try await validate()
        if export != nil { return try page.snapshot() }
        if pending == nil { pending = try await resumePending() }
        if let current = try await leaveObsoleteWait() { return current }
        if pending != nil { return try waiting() }
        return try await display(screen, offset: page.page)
    }

    func initialScreen() throws -> StorageScreen {
        guard let id = owner?.projectID else { return .home }
        let fixed = try allowedProject(id)
        if let ticket = owner?.cleanupTicket {
            guard !ticket.isEmpty else { throw ClientError.stale }
            project = fixed
            return .jobs(ticket)
        }
        return .project(fixed)
    }

    func allowedProject(_ id: String) throws -> StorageProject {
        let matches = projects.filter { $0.id.opaqueID == id.opaqueID }
        guard matches.count == 1, let selected = matches.first,
              owner?.projectID == nil || owner?.projectID.opaqueID == id.opaqueID else { throw ClientError.revoked }
        return selected
    }

    func refuse(_ error: Error) throws -> AdminSnapshot {
        if pending != nil { return try waiting("Could not verify the result. Check progress before trying again.") }
        if case ClientError.invalidRequest = error {
            return try page.snapshot(.refused, "Check the selected values and try again.")
        }
        let stale = WatchIssue(error) == .stale || WatchIssue(error) == .changed
        let message = stale ? "Storage changed. Refresh and review the current details." : "Could not load storage. Check your connection and refresh."
        page = StoragePage("Storage and backups", .init(title: "Review required", actions: ["refresh"]))
        return try page.snapshot(stale ? .stale : .refused, message)
    }

    func draft(_ name: String, values: [String: String]) async throws -> AdminSnapshot {
        try await validate()
        guard let limits = page.drafts[name], limits.count == values.count, values.allSatisfy({
            $0.value.utf8.count <= (limits[$0.key] ?? -1)
        }) else { throw ClientError.invalidRequest }
        if let ref = values["ref"] {
            guard let choice = page.choices[ref] else { throw ClientError.invalidRequest }
            return try await select(choice)
        }
        return try await saveDraft(name, values: values)
    }

    func propose(_ name: String) async throws -> AdminSnapshot {
        try await validate()
        guard page.actions.contains(name) else { throw ClientError.invalidRequest }
        switch name {
        case "check_operation": return try await reconcile()
        case "retry_original": return try await retry()
        case "save_export": return try await saveExport()
        case "open_ticket", "open_request", "open_note": return try await follow(name)
        default: return try await navigateOrConfirm(name)
        }
    }
}
