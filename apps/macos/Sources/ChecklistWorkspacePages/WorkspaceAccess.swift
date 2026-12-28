import ChecklistOverview
import ChecklistSharedWeb
import ChecklistTransport
import ChecklistWatchCore
import ChecklistWorkspaceSettings
import Foundation

/// A page holds one client. Query the live window again after every lookup.
@MainActor
struct WorkspaceAccess {
    let watcher: WatchModel
    let client: ChecklistClient
    let reads: (any LegacyAgentReads)?

    init?(watcher: WatchModel, reads: (any LegacyAgentReads)?) {
        guard let client = watcher.client, reads == nil || reads?.client === client else { return nil }
        self.watcher = watcher
        self.client = client
        self.reads = reads
    }

    func current(_ project: PageID?) -> Bool {
        guard !Task.isCancelled, watcher.client === client, watcher.status == .current,
              let projects = watcher.projects.value, !projects.isEmpty else { return false }
        guard let project else { return true }
        return projects.contains { PageID($0.id.project) == project }
    }

    func row(_ project: PageID) throws -> WatchRow {
        guard current(project), let rows = watcher.projects.value,
              let row = rows.first(where: { PageID($0.id.project) == project }) else { throw PageRefusal() }
        return row
    }

    func scope(_ project: PageID?) async throws -> InstallationScope {
        guard current(project) else { throw PageRefusal() }
        if let project { return try await client.currentProjectScope(project.text) }
        return try await client.currentScope()
    }
}

extension WorkspaceDeskBridge {
    func checked(_ project: PageID?) throws -> WorkspaceAccess {
        guard let access, access.current(project), !visibleProjects.isEmpty,
              project.map(visibleProjects.contains) ?? true else { throw PageRefusal() }
        return access
    }

    package func digestKey(project: PageID?) async throws -> String {
        let authority = try checked(project)
        let scope = try await authority.scope(project)
        _ = try checked(project)
        return try OverviewDigest.key(scope: scope, project: project?.text)
    }

    func check<T>(_ project: PageID, read: @MainActor (WorkspaceAccess) async throws -> T) async throws -> T {
        let authority = try checked(project)
        let grant = try authority.row(project).value["grant_generation"]
        let scope = try await authority.scope(project)
        let result = try await read(authority)
        guard try await authority.scope(project) == scope,
              try checked(project).row(project).value["grant_generation"] == grant else { throw PageRefusal() }
        return result
    }

    package func revalidateProject(_ project: PageID) async throws {
        try await check(project) { authority in
            guard let target = WorkspaceSettingsHandoff.resolve(projectID: project.text,
                visibleProjects: authority.watcher.projects.value ?? [], connected: true) else { throw PageRefusal() }
            _ = try await target.refreshed(using: authority.client)
        }
    }

    package func revalidateTicket(_ ticket: PageID, in project: PageID) async throws {
        try await check(project) { authority in
            let row = try await AgentTicket.read(WatchID(project.text, ticket.text), using: authority.client)
            guard row["trashed"].bool != true else { throw PageRefusal() }
        }
    }

    package func revalidateTriage(_ triage: PageID, in project: PageID) async throws {
        try await check(project) { authority in
            let data = try await authority.client.ownerRead(["v1", "projects", project.text, "triages"],
                project: project.text, arguments: [.init(name: "triage_id", value: triage.text)])
            let rows = try data.requireArray("groups")
            guard rows.count == 1, let row = rows.first,
                  WatchRow(row, project: project.text)?.id == WatchID(project.text, triage.text) else { throw PageRefusal() }
        }
    }

    package func validateProject(_ project: PageID) async -> Bool {
        (try? await revalidateProject(project)) != nil
    }

    package func validateTicket(_ ticket: PageID, in project: PageID) async -> Bool {
        (try? await revalidateTicket(ticket, in: project)) != nil
    }

    package func validateSettings(project: PageID) async -> Bool {
        guard await validateProject(project), let authority = try? checked(project) else { return false }
        return WorkspaceSettingsHandoff.resolve(projectID: project.text,
            visibleProjects: authority.watcher.projects.value ?? [], connected: true) != nil
    }

    package func validateRequest(project: PageID, kind: String, id: PageID) async -> Bool {
        do {
            try await check(project) { authority in
                let selector = PageProject(id: project.text, name: "").selector
                let path = ["v1", "owner", "web", "v1", "projects", selector, "requests", id.text]
                let data = try await authority.client.ownerRead(path, project: project.text)
                guard Self.matches(data["item"]["summary"], project: project, kind: kind, id: id) else { throw PageRefusal() }
            }
            return true
        } catch { return false }
    }

    static func matches(_ row: WatchValue, project: PageID, kind: String, id: PageID) -> Bool {
        guard ["request", "media"].contains(kind), row["kind"].string == kind,
              row["id"].string.opaqueID == id.text.opaqueID,
              row["project_id"].string.opaqueID == project.text.opaqueID else { return false }
        return row["status"].string == "open"
    }
}
