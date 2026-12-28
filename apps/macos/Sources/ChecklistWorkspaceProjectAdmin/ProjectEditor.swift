import ChecklistOwner
import ChecklistProjectSettings
import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation

enum SettingsSection: String, CaseIterable, Codable {
    case identity, context, defaults, workflow, statuses, tags
    var control: SettingsControl { .init("show_" + rawValue, rawValue.capitalized) }
}

struct ProjectEditor {
    let project: WatchValue
    let basis: ProjectRevision
    let taxonomy: ProjectTaxonomySnapshot
    let workspace: String?
    var selectedFolder: String?
    var section = SettingsSection.identity
    var identity: ProjectIdentity
    var context: ProjectContextDraft
    var defaults: ProjectDefaultsDraft
    var policy: WorkflowEditor
    var taxa = TaxonEditor()
    var pinIndex = 0

    init(project: WatchValue, id: String, taxonomy: WatchValue) throws {
        self.project = project
        basis = try ProjectRevision(project, project: id)
        self.taxonomy = try ProjectTaxonomySnapshot(taxonomy, project: id)
        let binding = project["workspace_binding"]
        if binding != .null { _ = try binding.requiredRevision() }
        workspace = try binding == .null ? nil : binding.requiredText("label")
        identity = ProjectIdentity(project)
        context = ProjectContextDraft(project)
        defaults = ProjectDefaultsDraft(project)
        policy = WorkflowEditor(project["policy"])
    }

    var title: String { project.text("name") ?? "Project settings" }
    var archived: Bool { project["archived"].bool == true }

    var display: SettingsDisplay {
        let groups: [SettingsGroup]
        if archived {
            groups = [.init("Archived project", detail: "Restore this project to make changes.",
                            actions: [.init("restore", "Restore project…", "primary")])]
        } else if let warning = unfinishedEdit(before: section.control.name) {
            groups = [.init(warning)]
        } else {
            switch section {
            case .identity: groups = identityGroups
            case .context: groups = contextGroups
            case .defaults: groups = defaultGroups
            case .workflow: groups = policy.groups(revision: basis.revision)
            case .statuses, .tags: groups = taxa.groups(in: taxonomy)
            }
        }
        return .init(title: title, section: section.control.name,
                     sections: archived ? [] : SettingsSection.allCases.map(\.control), groups: groups)
    }

    mutating func edit(_ name: String, values: [String: String]) throws {
        try display.validate(name, values: values)
        switch section {
        case .identity:
            identity.name = values.field("name")
            identity.prefix = values.field("prefix")
            identity.symbol = values.field("symbol")
            identity.accent = values.field("accent")
        case .context: try editContext(name, values)
        case .defaults: try editDefaults(name, values)
        case .workflow: try policy.edit(name, values)
        case .statuses, .tags: try taxa.edit(name, values, in: taxonomy)
        }
    }

    // The journal is shared across windows. Only a new visit takes its starting
    // section from that draft. Never carry row handles or previews across reads.
    mutating func resumeNavigation(from previous: Self) {
        show(previous.section)
        policy.kind = previous.policy.kind
        if context.decisions.map(\.wire) == previous.context.decisions.map(\.wire) {
            pinIndex = previous.pinIndex
        }
    }

    private mutating func show(_ next: SettingsSection) {
        section = next
        guard next == .statuses || next == .tags, !taxa.hasEdits else { return }
        let kind: ProjectTaxonomyKind = next == .tags ? .tag : .status
        if kind != taxa.kind { taxa = TaxonEditor(kind: kind) }
    }

    mutating func navigate(_ name: String) throws -> Bool {
        if let next = SettingsSection.allCases.first(where: { $0.control.name == name }) {
            show(next)
            return true
        }
        switch section {
        case .context: return movePin(name)
        case .workflow: return try policy.navigate(name)
        case .statuses, .tags: return try taxa.navigate(name, in: taxonomy)
        default: return false
        }
    }

    private var identityGroups: [SettingsGroup] {
        let fields: [SettingsField] = [
            .init("name", "Project name", identity.name),
            .init("prefix", "Future ticket prefix", identity.prefix, 12),
            .select("symbol", "Symbol", identity.symbol, ProjectIdentity.symbols),
            .select("accent", "Accent", identity.accent, ProjectIdentity.accents)
        ]
        var icons = [SettingsControl("choose_image", "Choose image…")]
        let imported = project["icon_asset"]["object_id"].string != nil
        if imported { icons.append(.init("clear_image", "Clear image…")) }
        let label = workspace.map { "Verified workspace · " + $0 } ?? "No verified binding"
        let selected = selectedFolder.map { "\nSelected folder · " + $0 + "\nAn enrolled host must verify the binding." } ?? ""
        return [
            .init("Project identity", draft: "edit_identity", fields: fields,
                  actions: [.init("save_identity", "Save identity", "primary")]),
            .init("Project icon", detail: imported ? "Using an imported image" : nil, actions: icons),
            .init("Workspace", detail: label + selected,
                  actions: [.init("choose_folder", "Choose folder…"), .init("copy_binding", "Copy instructions")]),
            .init("Project access", actions: [.init("archive", "Archive project…", "danger")])
        ]
    }
}
