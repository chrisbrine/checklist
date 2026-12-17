import Foundation

enum ProjectionClass: Hashable {
    case projects, workspace, ticketsList, ticketDetail, history, epics, triages, policy, taxonomy, projectDetail, agents, media, messages, other
}

struct ClassifiedProjection { let kind: ProjectionClass; let taskID: String? }

private enum ProjectionInvalidationRules {
    static let rootClasses: [String: ProjectionClass] = ["projects": .projects, "workspace": .workspace, "tickets": .ticketsList, "agents": .agents]
    static let projectSectionClasses: [String: ProjectionClass] = [
        "epics": .epics, "triages": .triages, "policy": .policy, "taxonomy": .taxonomy,
        "settings": .projectDetail, "icon": .projectDetail, "media": .media, "messages": .messages, "requests": .messages,
    ]
    static let taskSet: Set<ProjectionClass> = [.ticketsList, .ticketDetail, .history, .epics, .triages, .workspace, .agents, .messages]
    static let workSet: Set<ProjectionClass> = [.ticketsList, .ticketDetail, .history, .triages, .workspace, .media]
    static let taxSet: Set<ProjectionClass> = [.taxonomy, .ticketsList, .ticketDetail, .epics, .triages, .projectDetail, .projects, .workspace]
    static let msgSet: Set<ProjectionClass> = [.messages, .history, .ticketDetail, .ticketsList, .workspace, .agents]
    static let mediaSet: Set<ProjectionClass> = [.media, .workspace, .ticketsList, .ticketDetail, .messages]
    static let projSet: Set<ProjectionClass> = [.projects, .projectDetail, .policy, .taxonomy, .ticketsList, .epics, .triages, .agents, .workspace]
    static let agentSet: Set<ProjectionClass> = [.agents, .workspace, .ticketsList, .ticketDetail]
    static let entityClasses: [String: Set<ProjectionClass>] = [
        "task": taskSet, "ticket": taskSet, "relation": [.ticketsList, .ticketDetail, .history, .epics, .triages, .workspace],
        "attachment": workSet, "object": workSet.union([.projects, .projectDetail]), "attempt": workSet.union([.agents]),
        "review": workSet, "finding": workSet, "batch": workSet, "epic": [.epics, .ticketsList, .ticketDetail, .projectDetail, .workspace],
        "triage": [.triages, .ticketsList, .epics, .ticketDetail, .workspace], "group": [.triages, .ticketsList, .epics, .ticketDetail, .workspace],
        "status": taxSet, "tag": taxSet, "taxonomy": taxSet, "policy": [.policy, .projectDetail, .workspace],
        "project": projSet, "project_settings": projSet, "workspace": [.projects, .projectDetail, .workspace, .ticketsList, .agents],
        "message": msgSet, "delivery": msgSet, "request": msgSet, "human_request": msgSet, "direction": msgSet,
        "session": agentSet, "machine": agentSet, "agent": agentSet,
        "media_round": mediaSet, "media_item": mediaSet, "media_review_type": mediaSet,
        "media_intake": mediaSet, "media_review_context": mediaSet, "media_decision": mediaSet, "media_follow_up": mediaSet,
    ]
    static let commandPrefixes: [(String, String)] = [
        ("task_", "task"), ("work_", "task"), ("direction_", "direction"), ("finding_", "finding"), ("review_", "review"),
        ("batch_", "batch"), ("epic_", "epic"), ("triage_", "triage"), ("group_", "group"), ("status_", "status"),
        ("tag_", "tag"), ("policy_", "policy"), ("project_", "project"), ("message_", "message"),
        ("human_request_", "human_request"), ("attachment_", "attachment"), ("media_", "media_round"),
        ("session_", "session"), ("machine_", "machine"), ("agent_", "agent"),
    ]
    static let singleTaskCommands: Set<String> = ["task_edit", "task_transition", "task_complete", "task_archive"]

    static func classify(_ url: URL) -> ClassifiedProjection {
        let parts = url.pathComponents.filter { $0 != "/" }
        guard parts.count >= 2, parts[0] == "v1" else { return .init(kind: .other, taskID: nil) }
        if parts[1] == "projects", parts.count >= 3 { return classifyProjectRoute(parts, url: url) }
        return .init(kind: rootClasses[parts[1]] ?? .other, taskID: nil)
    }
    private static func classifyProjectRoute(_ parts: [String], url: URL) -> ClassifiedProjection {
        guard parts.count >= 4 else { return .init(kind: .projectDetail, taskID: nil) }
        if parts[3] == "tickets" { return parts.count >= 5 ? .init(kind: .ticketDetail, taskID: parts[4]) : .init(kind: .ticketsList, taskID: nil) }
        if parts[3] == "history" {
            let taskID = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems?.first(where: { $0.name == "task_id" })?.value
            return .init(kind: .history, taskID: taskID)
        }
        return .init(kind: projectSectionClasses[parts[3]] ?? .other, taskID: nil)
    }
    private static func matchesTask(entityKind: String, entityID: String, routeTask: String?) -> Bool {
        guard (entityKind == "task" || entityKind == "ticket"), entityID != "*", let routeTask else { return true }
        return routeTask.opaqueID == entityID.opaqueID
    }
    static func matches(_ key: ProjectionKey, project: String?, entityKind: String?, entityID: String?) -> Bool {
        if let project, let keyProject = key.query.projectID, keyProject.opaqueID != project.opaqueID { return false }
        guard let entityKind, let entityID, let affected = entityClasses[entityKind] else {
            return key.query.projectID.opaqueID == project.opaqueID || key.query.projectID == nil
        }
        let route = classify(key.query.url)
        return affected.contains(route.kind) && matchesTask(entityKind: entityKind, entityID: entityID, routeTask: route.taskID)
    }
    static func commandTarget(_ intent: OwnerIntent) -> (String?, String?) {
        guard let kind = commandPrefixes.first(where: { intent.method.hasPrefix($0.0) })?.1 else { return (nil, nil) }
        guard singleTaskCommands.contains(intent.method),
              let object = try? JSONSerialization.jsonObject(with: intent.arguments) as? [String: Any],
              let taskID = object["task_id"] as? String, !taskID.isEmpty else { return (kind, "*") }
        return (kind, taskID)
    }
}

extension ChecklistClient {
    func invalidateProjections(matching predicate: (ProjectionKey) -> Bool) {
        cache.purge(where: predicate)
        for (key, read) in reads where predicate(key) { read.task.cancel(); reads[key] = nil }
    }
    func invalidateProjections(for changes: [ResourceInvalidation]) {
        guard !changes.isEmpty else { return }
        invalidateProjections { key in
            changes.contains { change in
                if change.kind == "grant_revoked" || change.kind == "scope_revoked" {
                    return change.projectID == nil || key.query.projectID.opaqueID == change.projectID.opaqueID || key.query.projectID == nil
                }
                return ProjectionInvalidationRules.matches(key, project: change.projectID, entityKind: change.entityKind, entityID: change.entityID)
            }
        }
    }
    func invalidateProjections(forCommitted intent: OwnerIntent) {
        let project = intent.target.projectID
        let (kind, id) = ProjectionInvalidationRules.commandTarget(intent)
        guard let kind else { invalidateProjections(project: project); return }
        invalidateProjections { ProjectionInvalidationRules.matches($0, project: project, entityKind: kind, entityID: id) }
    }
}
