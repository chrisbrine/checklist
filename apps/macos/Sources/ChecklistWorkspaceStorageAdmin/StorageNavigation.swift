import ChecklistPreferences
import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation

enum StorageDestination { case settings, catalog, export }

enum StorageScreen {
    case home, projects(StorageDestination), history, plan, backup, restore
    case project(StorageProject), files(MissingStorageQuery), missing
    case receipts(String?), receipt(String, String, String?)
    case archived(String?), jobs(String), job(String, String)

    func sameEditor(as previous: Self) -> Bool {
        switch (previous, self) {
        case (.home, .home): true
        case (.project(let old), .project(let new)): old.id.opaqueID == new.id.opaqueID
        default: false
        }
    }
}

extension StorageVisit {
    func navigateOrConfirm(_ name: String) async throws -> AdminSnapshot {
        switch name {
        case "back":
            export = nil
            let (previous, offset) = history.popLast() ?? (.home, 0)
            return try await display(previous, offset: offset)
        case "refresh": return try await refresh()
        case "previous_page": return try await display(screen, offset: page.page - 1)
        case "next_page": return try await display(screen, offset: page.page + 1)
        case "show_projects": return try await go(.projects(.settings))
        case "select_export": return try await go(.projects(.export))
        case "check_catalog": return try await go(.projects(.catalog))
        case "show_history": return try await go(.history)
        default: return try await projectAction(name)
        }
    }

    func projectAction(_ name: String) async throws -> AdminSnapshot {
        switch name {
        case "check_files":
            return try await go(.files(.init(project: projectKey(), historical: false, after: nil)))
        case "load_receipts": return try await go(.receipts(nil))
        case "load_jobs": return try await go(.archived(nil))
        case "show_items", "show_objects", "show_cache":
            guard case .receipt(let id, _, _) = screen else { throw ClientError.stale }
            let section = name == "show_cache" ? "source_build_cache" : String(name.dropFirst(5))
            return try await display(.receipt(id, section, nil))
        case "more_files", "more_receipts", "more_results": return try await more()
        default: return try await confirm(makeChange(name))
        }
    }

    private func more() async throws -> AdminSnapshot {
        guard let cursor = page.next else { throw ClientError.stale }
        switch screen {
        case .files(let query):
            return try await go(.files(.init(project: query.project, historical: query.historical, after: cursor)))
        case .receipts: return try await go(.receipts(cursor))
        case .receipt(let id, let section, _): return try await go(.receipt(id, section, cursor))
        case .archived: return try await go(.archived(cursor))
        default: throw ClientError.stale
        }
    }

    func select(_ choice: StorageChoice) async throws -> AdminSnapshot {
        switch choice {
        case .project(let selected): return try await selectProject(selected)
        case .backup(let selected):
            backup = selected
            restore = nil
            detail = .null
            return try await go(.backup)
        case .missing(let selected):
            missing = selected
            return try await go(.missing)
        case .receipt(let id): return try await go(.receipt(id, "items", nil))
        case .ticket(let id): return try await go(.jobs(id))
        case .job(let id):
            guard case .jobs(let task) = screen else { throw ClientError.stale }
            return try await go(.job(task, id))
        }
    }

    private func selectProject(_ selected: StorageProject) async throws -> AdminSnapshot {
        guard case .projects(let destination) = screen else { throw ClientError.stale }
        let selected = try allowedProject(selected.id)
        try await validate(selected.id)
        project = selected
        switch destination {
        case .catalog: return try await go(.files(.init(project: selected.id, historical: true, after: nil)))
        case .settings: return try await go(.project(selected))
        case .export: return try await go(.backup)
        }
    }

    func projectKey() throws -> String {
        guard let project, !project.archived else { throw ClientError.stale }
        return try allowedProject(project.id).id
    }

    func go(_ next: StorageScreen) async throws -> AdminSnapshot {
        if history.count == 64 { history.removeFirst() }
        history.append((screen, page.page))
        return try await display(next)
    }

    func refresh() async throws -> AdminSnapshot {
        if page.display.groups.first?.title == "Review required" {
            history = []
            screen = try owner?.projectID.map { .project(try allowedProject($0)) } ?? .home
        }
        return try await display(screen)
    }

    func display(_ next: StorageScreen, offset: Int = 0) async throws -> AdminSnapshot {
        try await validate()
        let previous = screen
        screen = next
        editors.removeAll()
        var updated = try await build(next, offset: offset)
        try await validate()
        // A live reread can preserve unsent input only inside the same visit
        // and editor. Snapshot versions and selection handles are still fresh.
        if next.sameEditor(as: previous), !page.drafts.isEmpty, !updated.drafts.isEmpty {
            updated.display.scope = page.display.scope
        }
        if !history.isEmpty { updated.display.groups[0].actions.append("back") }
        if let receipt {
            updated.display.groups.insert(receipt, at: 0)
            self.receipt = nil
        }
        page = updated
        return try updated.snapshot()
    }

    private func build(_ next: StorageScreen, offset: Int) async throws -> StoragePage {
        switch next {
        case .home: return try await home()
        case .projects(let purpose): return projectList(purpose, offset: offset)
        case .history: return retentionHistory(offset)
        case .plan: return try inventory(offset)
        case .backup: return try await backupPage()
        case .restore: return try restorePage(offset)
        case .project(let selected): return try await projectPage(selected)
        default: return try await cleanupPage(next, offset: offset)
        }
    }
}
