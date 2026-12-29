import ChecklistSharedWeb
import ChecklistTransport
import ChecklistWatchCore
import ChecklistWorkspacePeople
import ChecklistWorkspaceSummary
import Foundation

/// Central registration point wiring `ChecklistWorkspacePeople` and `ChecklistWorkspaceSummary`
/// into `PageRegistry` without exposing `ChecklistClient` or signing authorities to either surface.
@MainActor
package enum WorkspacePageRegistry {
    package static let agentsName = "agents"
    package static let activityName = "activity"
    package static let overviewName = "overview"
    package static let projectInfoName = "project_info"

    package static func project(_ row: WatchRow) -> PageProject {
        PageProject(id: row.id.project, name: row.title, archived: row.value["archived"].bool == true,
                    grantGeneration: row.value["grant_generation"].display)
    }

    /// Only Activity and Agents offer explicit historical reads. Overview is an active aggregate.
    package static func projects(for page: String, rows: [WatchRow]) -> [PageProject] {
        let catalog = rows.map { project($0) }
        return page == overviewName ? catalog.filter { !$0.archived } : catalog
    }

    package static func agents(projects: [PageProject], desk: any PeopleDesk) -> PageRegistry {
        let registry = PageRegistry()
        registry.register(agentsName) { _ in AgentsSurface(projects: projects, desk: desk) }
        return registry
    }

    package static func activity(projects: [PageProject], desk: any ActivityDesk, selected: String? = nil) -> PageRegistry {
        let registry = PageRegistry()
        registry.register(activityName) { _ in ActivitySurface(projects: projects, desk: desk, selected: selected) }
        return registry
    }

    package static func overview(projects: [PageProject], desk: any OverviewDesk) -> PageRegistry {
        let registry = PageRegistry()
        registry.register(overviewName) { _ in OverviewSurface(projects: projects, desk: desk) }
        return registry
    }

    package static func projectInfo(project: PageProject, desk: any ProjectInfoDesk) -> PageRegistry {
        let registry = PageRegistry()
        registry.register(projectInfoName) { _ in ProjectInfoSurface(project: project, desk: desk) }
        return registry
    }
}
