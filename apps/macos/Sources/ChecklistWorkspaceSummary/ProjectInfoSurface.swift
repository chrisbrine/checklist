import ChecklistSharedWeb
import Foundation

/// Shared Project Info surface conforming to `PageSurface`.
/// Pinned to one selected project, exposes only its verified displayed icon via `lists(_:)`,
/// and hands off settings edits to native `ChecklistWorkspaceSettings` via `native_sheet`.
@MainActor
package final class ProjectInfoSurface: PageSurface {
    package let title = "Project Info"
    package private(set) var projects: [PageProject]
    package let start: [String: String]
    package let routes = SummaryReads.projectInfoRoutes
    package let replyFields = SummaryReads.projectInfoFields
    package let cursorNames: [String: String] = [:]

    private let selectedProject: PageID
    private weak var desk: (any ProjectInfoDesk)?
    private var displayedIcon: VerifiedIcon?

    package init(project: PageProject, desk: any ProjectInfoDesk) {
        self.projects = [project]
        self.selectedProject = PageID(project.id)
        self.start = ["project": project.id, "tab": "info"]
        self.desk = desk
    }

    package var capabilities: [String] {
        SummaryReads.surfaceCapabilities(for: requests)
    }

    package let requests: [String: PageRequestRule] = [
        "open_project": .init(["project_id"], press: true),
        "native_sheet": .init(["sheet", "project_id"], press: true),
    ]

    package func prepare() async { desk?.keep([selectedProject]) }

    package func accepts(_ address: PageAddress) -> Bool {
        SummaryReads.acceptsProjectInfo(address, project: selectedProject)
    }

    package func delivered(_ reply: PageValue, for address: PageAddress) throws {
        guard reply["schema_version"].number == 1 else { throw PageRefusal() }
        let item = reply["item"]
        if address.path.count == 2 {
            guard item["id"].id == selectedProject else { throw PageRefusal() }
            let icon = item["icon"]
            if let version = icon["version"].text, let sha256 = icon["sha256"].text {
                displayedIcon = .init(version: version, sha256: sha256)
            } else {
                displayedIcon = nil
            }
        } else {
            guard item["project_id"].id == selectedProject else { throw PageRefusal() }
        }
    }

    /// Only the displayed project icon by exact version and SHA-256 digest; never attachments or takes.
    package func lists(_ file: PageFile) -> Bool {
        guard file.attachment == nil,
              file.project == selectedProject,
              let displayedIcon else { return false }
        return file.version == displayedIcon.version && file.digest == displayedIcon.sha256
    }

    package func classes(of change: PageChange) -> [String] {
        SummaryReads.projectInfoClasses(family: change.family, kind: change.kind)
    }

    package func scope(to projects: [PageProject]) {
        self.projects = projects.filter { PageID($0.id) == selectedProject }
        if self.projects.isEmpty { displayedIcon = nil }
        desk?.keep(Set(self.projects.map { PageID($0.id) }))
    }

    package func changed() { desk?.reread() }
    package func end() { displayedIcon = nil }

    package func perform(_ request: PageRequest) async throws -> [String: String] {
        try action(for: request)()
        return [:]
    }

    package func offer(_ request: PageRequest) {
        guard (try? action(for: request)) != nil else { return }
        let label = request.kind == "native_sheet" ? "Open project settings" : "Open project"
        desk?.offer(label) { [weak self] in try? self?.action(for: request)() }
    }

    private func action(for request: PageRequest) throws -> @MainActor () -> Void {
        guard let desk, !projects.isEmpty else { throw PageRefusal() }
        let project = PageID(request.text("project_id"))
        guard project == selectedProject else { throw PageRefusal() }
        switch request.kind {
        case "open_project":
            return { desk.openProject(project) }
        case "native_sheet":
            guard request.text("sheet") == "project_settings" else { throw PageRefusal() }
            return { desk.openSettings(project: project) }
        default:
            throw PageRefusal()
        }
    }
}

private struct VerifiedIcon: Equatable {
    let version: String
    let sha256: String
}
