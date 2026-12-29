import Foundation

enum ProjectionClass: Hashable, CaseIterable {
    case projects, workspace, ticketsList, ticketDetail, history, epics, triages, policy, taxonomy
    case projectDetail, agents, media, messages, orchestrator, backups, integrations, other
}
struct ClassifiedProjection { let kind: ProjectionClass; let taskID: String? }

package struct DesktopAlertCategories: OptionSet, Sendable, Equatable {
    package let rawValue: Int; package init(rawValue: Int) { self.rawValue = rawValue }
    package static let requests = Self(rawValue: 1 << 0), media = Self(rawValue: 1 << 1), tickets = Self(rawValue: 1 << 2)
    package static let all: Self = [.requests, .media, .tickets]
}

package enum ProjectionInvalidationRules {
    package static func changesMedia(_ family: String?, kind: String = "") -> Bool {
        !isBackupKind(kind) && !familiesWithoutMedia.contains(family ?? "")
    }
    package static func changesOwnerInbox(_ change: ResourceInvalidation, includesMedia: Bool = false) -> Bool {
        if isLifecycleOrScope(change.kind) { return true }
        if isBackupKind(change.kind) { return false }
        guard let family = change.entityKind else { return true }
        if family.hasPrefix("media_") { return includesMedia }
        if family == "task" || family == "ticket" { return isInboxAffectingTaskKind(change.kind) }
        return !familiesWithoutOwnerInbox.contains(family)
    }
    package static func changesAdmission(_ change: ResourceInvalidation) -> Bool {
        if isLifecycleOrScope(change.kind) || isBackupKind(change.kind) { return true }
        guard let family = change.entityKind else { return true }
        return admissionFamilies.contains(family) || !entityClasses.keys.contains(family) && !family.hasPrefix("media_")
    }
    package static func changesOrchestrator(_ change: ResourceInvalidation) -> Bool {
        if isLifecycleOrScope(change.kind) || change.kind.contains("orchestrator") { return true }
        if isBackupKind(change.kind) { return false }
        guard let family = change.entityKind else { return change.projectID == nil }
        return ["orchestrator", "session", "agent", "machine"].contains(family)
    }
    package static func desktopAlertCategories(for change: ResourceInvalidation) -> DesktopAlertCategories {
        if isLifecycleOrScope(change.kind) { return .all }
        if isBackupKind(change.kind) { return [] }
        guard let family = change.entityKind else { return .all }
        if family == "delivery" { return [] }
        var categories: DesktopAlertCategories = []
        if changesOwnerInbox(change, includesMedia: false) { categories.insert(.requests) }
        if changesMedia(family, kind: change.kind), family != "request", family != "human_request" { categories.insert(.media) }
        if taskAlertFamilies.contains(family) { categories.insert(.tickets) }
        return categories
    }
    package static func changesDesktopAlerts(_ change: ResourceInvalidation) -> Bool {
        change.delivery != nil || !desktopAlertCategories(for: change).isEmpty
    }
    private static func isLifecycleOrScope(_ kind: String) -> Bool { ["reconnect", "grant_revoked", "scope_revoked"].contains(kind) }
    private static func isBackupKind(_ kind: String) -> Bool { kind.hasPrefix("backup_") || kind.hasPrefix("restore_") }
    private static func isInboxAffectingTaskKind(_ kind: String) -> Bool {
        let lower = kind.lowercased()
        return ["cancel", "archive", "trash", "delete", "purge", "bulk", "review", "request", "restore", "submit"]
            .contains { lower.contains($0) }
    }
    private static let familiesWithoutOwnerInbox: Set<String> = [
        "agent", "attachment", "attempt", "backup", "backup_generation", "batch", "delivery", "direction", "epic",
        "finding", "group", "integration", "message", "object", "policy", "relation", "restore", "session",
        "status", "tag", "taxonomy", "triage", "wait",
    ]
    private static let admissionFamilies: Set<String> = [
        "backup", "backup_generation", "batch", "command", "grant", "import_receipt",
        "operation", "policy", "project", "project_settings", "restore", "workspace",
    ]
    private static let taskAlertFamilies: Set<String> = [
        "grant", "import_receipt", "project", "project_settings", "task", "ticket", "workspace",
    ]
    private static let familiesWithoutMedia: Set<String> = [
        "agent", "attachment", "attempt", "backup", "batch", "browser_reader", "delivery", "direction", "epic", "finding", "group", "integration", "machine", "message",
        "object", "orchestrator", "policy", "relation", "review", "session", "status", "tag", "task", "taxonomy", "ticket", "triage", "workspace",
    ]
    static let rootClasses: [String: ProjectionClass] = [
        "projects": .projects, "workspace": .workspace, "tickets": .ticketsList,
        "agents": .agents, "orchestrator": .orchestrator, "backups": .backups, "integrations": .integrations,
    ]
    static let sectionClasses: [String: ProjectionClass] = [
        "epics": .epics, "triages": .triages, "batches": .triages, "policy": .policy, "taxonomy": .taxonomy, "settings": .projectDetail,
        "icon": .projectDetail, "media": .media, "messages": .messages, "requests": .messages, "review-requests": .ticketDetail,
    ]
    static let allClasses = Set(ProjectionClass.allCases)
    static let workSet: Set<ProjectionClass> = [.ticketsList, .ticketDetail, .history, .triages, .workspace]
    static let taskSet: Set<ProjectionClass> = workSet.union([.projects, .epics, .agents, .messages])
    static let taxSet: Set<ProjectionClass> = [.taxonomy, .ticketsList, .ticketDetail, .epics, .triages, .projectDetail, .projects, .workspace]
    static let msgSet: Set<ProjectionClass> = [.messages, .history, .ticketDetail, .ticketsList, .workspace, .agents]
    static let mediaSet: Set<ProjectionClass> = [.workspace, .ticketsList, .ticketDetail, .messages]
    static let agentSet: Set<ProjectionClass> = [.agents, .orchestrator, .projects, .workspace, .ticketsList, .ticketDetail, .history]
    static let triageSet: Set<ProjectionClass> = [.projects, .triages, .ticketsList, .epics, .ticketDetail, .workspace]
    static let backupSet: Set<ProjectionClass> = [.backups, .workspace, .projects, .projectDetail]
    static let entityClasses: [String: Set<ProjectionClass>] = [
        "task": taskSet, "ticket": taskSet, "relation": [.projects, .ticketsList, .ticketDetail, .history, .epics, .triages, .workspace],
        "attachment": workSet.union([.backups]), "object": workSet.union([.projects, .projectDetail, .backups]),
        "attempt": workSet.union([.agents]), "review": workSet, "finding": workSet, "batch": workSet,
        "epic": [.projects, .epics, .ticketsList, .ticketDetail, .projectDetail, .workspace], "triage": triageSet, "group": triageSet,
        "status": taxSet, "tag": taxSet, "taxonomy": taxSet,
        "policy": [.policy, .projectDetail, .projects, .ticketsList, .ticketDetail, .workspace, .backups],
        "project": allClasses, "project_settings": allClasses, "import_receipt": allClasses,
        "workspace": [.projects, .projectDetail, .workspace, .ticketsList, .agents],
        "message": msgSet, "delivery": msgSet, "request": msgSet, "human_request": msgSet, "direction": msgSet,
        "session": agentSet, "machine": agentSet, "agent": agentSet,
        "orchestrator": [.orchestrator, .agents, .workspace, .projects, .projectDetail],
        "backup": backupSet, "backup_generation": backupSet, "restore": backupSet,
        "integration": [.integrations, .ticketsList, .ticketDetail, .workspace],
    ]
    static let prefixOverrides: [(String, String)] = [
        ("work_", "task"), ("import_", "import_receipt"), ("storage_", "object"), ("cleanup_", "object"),
        ("human_request_", "human_request"), ("checklist_orchestrator_", "orchestrator"), ("media_", "media_round"),
        ("external_item_", "integration"),
    ]
    static let singleTaskCommands: Set<String> = ["task_edit", "task_transition", "task_complete", "task_archive"]
    static let readOnlyCommands: Set<String> = ["attachment_read", "attachment_read_release", "media_original_read"]

    static func classify(_ url: URL) -> ClassifiedProjection {
        let parts = url.pathComponents.filter { $0 != "/" }
        guard parts.count >= 2, parts[0] == "v1" else { return .init(kind: .other, taskID: nil) }
        if parts[1] == "projects", parts.count >= 3 { return classifyProject(parts, url: url) }
        if ["queries", "commands"].contains(parts[1]), parts.count >= 3 {
            return .init(kind: classifyNamed(parts[2]), taskID: nil)
        }
        let takes = parts[1] == "workspace" && url.query?.contains("owner_inbox_kind=media") == true
        return .init(kind: takes ? .media : rootClasses[parts[1]] ?? .other, taskID: nil)
    }
    private static func classifyNamed(_ name: String) -> ProjectionClass {
        if name.hasPrefix("media_") { return .media }
        if name.hasPrefix("backup_") || name.hasPrefix("restore_") { return .backups }
        if name.hasPrefix("integration_") || name.hasPrefix("external_item_") { return .integrations }
        return .other
    }
    private static func classifyProject(_ parts: [String], url: URL) -> ClassifiedProjection {
        guard parts.count >= 4 else { return .init(kind: .projectDetail, taskID: nil) }
        if parts[3] == "tickets" {
            guard parts.count >= 5 else { return .init(kind: .ticketsList, taskID: nil) }
            let narrow = parts[4] != "by-key" && parts.count >= 6 && (parts[5] == "attachments" || parts[5] == "health")
            return .init(kind: .ticketDetail, taskID: narrow ? parts[4] : nil)
        }
        if parts[3] == "history" { return .init(kind: .history, taskID: URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems?.first { $0.name == "task_id" }?.value) }
        return .init(kind: sectionClasses[parts[3]] ?? .other, taskID: nil)
    }
    private static func matchesTask(_ kind: String, _ id: String, _ routeTask: String?) -> Bool {
        guard (kind == "task" || kind == "ticket"), id != "*", let routeTask else { return true }
        return routeTask.opaqueID == id.opaqueID
    }
    private static func matchesRoute(_ route: ClassifiedProjection, project: String?, entityKind: String?, entityID: String?, own: Bool) -> Bool {
        if entityKind == "integration" { return project == nil ? route.kind == .integrations : entityClasses["integration"]!.contains(route.kind) }
        guard let entityKind, let entityID, let affected = entityKind.hasPrefix("media_") ? mediaSet : entityClasses[entityKind] else { return own }
        return route.kind == .other || (affected.contains(route.kind) && matchesTask(entityKind, entityID, route.taskID))
    }
    static func matches(_ key: ProjectionKey, project: String?, entityKind: String?, entityID: String?, kind: String = "") -> Bool {
        let own = key.query.projectID == nil || key.query.projectID.opaqueID == project.opaqueID
        guard own || project == nil else { return false }
        if ["grant_revoked", "scope_revoked"].contains(kind) { return true }
        let route = classify(key.query.url)
        return route.kind == .media ? changesMedia(entityKind, kind: kind) : matchesRoute(route, project: project, entityKind: entityKind, entityID: entityID, own: own)
    }
    static func commandTarget(_ intent: OwnerIntent) -> (String?, String?) {
        let kind = prefixOverrides.first(where: { intent.method.hasPrefix($0.0) })?.1 ?? intent.method.firstIndex(of: "_").flatMap { let s = String(intent.method[..<$0]); return entityClasses[s] != nil ? s : nil }
        guard let kind else { return (nil, nil) }
        guard singleTaskCommands.contains(intent.method), let object = try? JSONSerialization.jsonObject(with: intent.arguments) as? [String: Any],
              let taskID = object["task_id"] as? String, !taskID.isEmpty else { return (kind, "*") }
        return (kind, taskID)
    }
}

extension ChecklistClient {
    func invalidateProjections(matching predicate: (ProjectionKey) -> Bool) {
        cache.purge(where: predicate); for (key, read) in reads where predicate(key) { read.task.cancel(); reads[key] = nil }
    }
    func invalidateProjections(for changes: [ResourceInvalidation]) {
        invalidateProjections { key in
            changes.contains { ProjectionInvalidationRules.matches(key, project: $0.projectID, entityKind: $0.entityKind, entityID: $0.entityID, kind: $0.kind) }
        }
    }
    func invalidateProjections(forCommitted intent: OwnerIntent) {
        guard !ProjectionInvalidationRules.readOnlyCommands.contains(intent.method) else { return }
        let (kind, id) = ProjectionInvalidationRules.commandTarget(intent)
        guard let kind else { invalidateProjections(project: intent.target.projectID); return }
        invalidateProjections { ProjectionInvalidationRules.matches($0, project: intent.target.projectID, entityKind: kind, entityID: id) }
    }
}
