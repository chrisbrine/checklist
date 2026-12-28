import ChecklistSharedWeb
import Foundation

/// Shared Project Info surface conforming to `PageSurface`.
/// Pinned to one selected project, binds only its verified displayed icon by exact version and SHA-256,
/// validates independent per-part revisions, and hands off settings edits with fresh host revalidation.
@MainActor
package final class ProjectInfoSurface: PageSurface {
    package let title = "Project Info"
    package private(set) var projects: [PageProject]
    package let start: [String: String]
    package let routes = SummaryReads.projectInfoRoutes
    package let replyFields = SummaryReads.projectInfoFields
    package let cursorNames: [String: String] = [:]

    private let selectedProject: PageID
    private let desk: any ProjectInfoDesk
    private var reads: [String: UUID] = [:]
    private var displayed: PageAddress?
    private var showsInfo: Bool { displayed?.query["view"] == "info" }
    private var displayedIcon: VerifiedIcon?
    private var revisions = PartRevisions()

    package init(project: PageProject, desk: any ProjectInfoDesk) {
        (self.projects, self.selectedProject, self.desk) = ([project], PageID(project.id), desk)
        self.start = ["project": project.id, "tab": "info"]
    }

    package let capabilities = ["chrome", "native_page", "native_sheet", "open_project", "place"]

    package let requests: [String: PageRequestRule] = [
        "open_project": .init(["project_id"], press: true),
        "native_sheet": .init(["sheet", "project_id"], press: true),
    ]

    package func prepare() async { desk.keep(projects.isEmpty ? [] : [selectedProject]) }

    package func accepts(_ address: PageAddress) -> Bool {
        guard !projects.isEmpty, SummaryReads.acceptsProjectInfo(address, project: selectedProject) else { return false }
        if address.path.count == 2, !showsInfo || address.query["view"] == "info" {
            displayed = nil
            displayedIcon = nil
        }
        reads[part(address)] = address.readID
        return true
    }

    private func part(_ address: PageAddress) -> String {
        // The heading requests the plain project while Info loads its extended projection.
        address.path.count == 2 ? address.query["view"] ?? "project" : address.path.last ?? ""
    }

    package func delivered(_ reply: PageValue, for address: PageAddress) throws {
        guard !projects.isEmpty, !Task.isCancelled, reads[part(address)] == address.readID,
              reply["schema_version"].number == 1, address.project == selectedProject else { throw PageRefusal() }
        reads[part(address)] = nil
        let item = reply["item"]
        if address.path.count == 2 { try deliverProjectPart(item, for: address) }
        else if address.path.count == 3, address.path[2] == "policy" { try deliverPolicyPart(item) }
        else if address.path.count == 3, address.path[2] == "taxonomy" { try deliverTaxonomyPart(item) }
        else { throw PageRefusal() }
    }

    /// Authorizes ONLY the currently displayed icon by exact project, version, and SHA-256 digest.
    package func lists(_ file: PageFile) -> Bool {
        guard !projects.isEmpty, file.project == selectedProject, let displayedIcon,
              file.iconID == displayedIcon.objectID else { return false }
        return file.version == displayedIcon.version && file.digest == displayedIcon.sha256
    }

    package func classes(of change: PageChange) -> [String] {
        SummaryReads.projectInfoClasses(family: change.family, kind: change.kind)
    }

    package func kept(of place: PageValue) -> String? {
        guard !place.names.isEmpty, !projects.isEmpty else { return nil }
        if let project = place["project"].id, project != selectedProject { return nil }
        return SummaryReads.canonicalJSON(["details_open": place["details_open"].flag == true, "project": selectedProject.text] as [String: Any])
    }

    package func scope(to projects: [PageProject]) {
        self.projects = projects.filter { PageID($0.id) == selectedProject }
        if self.projects.isEmpty { end() }
        desk.keep(Set(self.projects.map { PageID($0.id) }))
    }

    private func invalidate() {
        reads.removeAll()
        displayed = nil
        displayedIcon = nil
    }

    package func changed() {
        invalidate()
        desk.reread()
    }

    package func end() {
        projects = []
        invalidate()
    }

    private func allowed(_ request: PageRequest) -> Bool {
        guard displayed != nil, PageID(request.text("project_id")) == selectedProject else { return false }
        let fields = Set(request.fields.keys)
        if request.kind == "open_project" { return fields == ["project_id"] }
        return request.kind == "native_sheet" && fields == ["sheet", "project_id"]
            && request.text("sheet") == "project_settings"
    }

    package func perform(_ request: PageRequest) async throws -> [String: String] {
        guard allowed(request), let stamp = displayed?.readID else { throw PageRefusal() }
        let settings = request.kind == "native_sheet"
        let valid = settings ? await desk.validateSettings(project: selectedProject) : await desk.validateProject(selectedProject)
        guard valid, stamp == displayed?.readID, !Task.isCancelled else { throw PageRefusal() }
        if settings { desk.openSettings(project: selectedProject) }
        else { desk.openProject(selectedProject) }
        return [:]
    }

    package func offer(_ request: PageRequest) {
        guard allowed(request), let stamp = displayed?.readID else { return }
        desk.offer(request.kind == "native_sheet" ? "Open project settings" : "Open project") { [weak self] in
            Task { @MainActor [weak self] in
                guard let self, stamp == displayed?.readID else { return }
                _ = try? await perform(request)
            }
        }
    }

    private func deliverProjectPart(_ item: PageValue, for address: PageAddress) throws {
        guard let current = projects.first, item["id"].id == selectedProject, item["selector"].text == current.selector,
              let revision = SummaryReads.parsePositiveRevision(item["revision"].text),
              revision >= revisions.project else { throw PageRefusal() }
        // A late heading reply at the same revision cannot replace Info's icon or cancel a Settings check.
        if showsInfo, address.query.isEmpty, revision == revisions.project { return }
        displayed = address
        revisions.project = revision
        displayedIcon = VerifiedIcon(item["icon"])
    }

    private func deliverPolicyPart(_ item: PageValue) throws {
        guard item["project_id"].id == selectedProject,
              let revision = SummaryReads.parsePositiveRevision(item["revision"].text),
              revision >= revisions.policy else { throw PageRefusal() }
        revisions.policy = revision
    }

    private func deliverTaxonomyPart(_ item: PageValue) throws {
        guard item["project_id"].id == selectedProject,
              let revision = SummaryReads.parsePositiveRevision(item["revision"].text),
              revision >= revisions.taxonomy else { throw PageRefusal() }
        for row in item["statuses"].rows + item["tags"].rows {
            if let project = row["project_id"].id, project != selectedProject { throw PageRefusal() }
        }
        revisions.taxonomy = revision
    }
}

private struct VerifiedIcon {
    let objectID: PageID
    let version: String
    let sha256: String

    init?(_ icon: PageValue) {
        guard let id = icon["object_id"].id, let version = icon["version"].text,
              SummaryReads.parsePositiveRevision(version) != nil,
              let sha = icon["sha256"].text, SummaryReads.isValidSHA256(sha) else { return nil }
        (objectID, self.version, sha256) = (id, version, sha)
    }
}

private struct PartRevisions {
    var project: UInt64 = 0
    var policy: UInt64 = 0
    var taxonomy: UInt64 = 0
}
