import ChecklistOwner
import ChecklistProjectSettings
import ChecklistTransport
import Foundation

/// The draft is scoped to the installation's journal and one project. Previews, file
/// choices and remap handles never outlive the exact display that produced them.
struct SettingsDraft: Codable {
    var revision: Int64
    let section: SettingsSection
    var fields: [String: WatchValue]
    private let original: [String: String]
    let mode: String
    let kind: String?
    let pin: Int
    var taxon: TaxonDraft?

    init(_ editor: ProjectEditor) throws {
        revision = editor.basis.revision
        section = editor.section
        fields = Self.changes(editor)
        original = try Self.baselines(editor.project, keys: fields.keys)
        mode = editor.policy.draft.mode
        kind = editor.policy.kind
        pin = editor.pinIndex
        taxon = TaxonDraft(editor.taxa)
    }

    private static func changes(_ editor: ProjectEditor) -> [String: WatchValue] {
        var changed = editor.defaults.edits(from: .init(editor.project))
        let identity = editor.identity
        let old = ProjectIdentity(editor.project)
        if identity.name != old.name { changed["name"] = .string(identity.name) }
        if identity.prefix != old.prefix { changed["key_prefix"] = .string(identity.prefix) }
        if identity.symbol != old.symbol { changed["icon"] = .string(identity.symbol) }
        if identity.accent != old.accent { changed["accent"] = .string(identity.accent) }
        let context = ProjectContextDraft(editor.project)
        if editor.context.brief != context.brief { changed["brief"] = .string(editor.context.brief) }
        let pins = editor.context.decisions.map(\.wire)
        if pins != context.decisions.map(\.wire) { changed["pinned_decisions"] = .array(pins) }
        if editor.policy.draft.policy != editor.project["policy"].fields { changed["policy"] = editor.policy.draft.wire }
        return changed
    }

    func content() throws -> Data? {
        guard !fields.isEmpty || taxon != nil else { return nil }
        return try JSONEncoder().encode(self)
    }

    private static func baselines(_ project: WatchValue, keys: Dictionary<String, WatchValue>.Keys) throws -> [String: String] {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        return try Dictionary(uniqueKeysWithValues: keys.map { ($0, try encoder.encode(project[$0]).ownerDigest) })
    }

    // Retire only the fields this command saved. A change from another window
    // must never turn an older unsent value into a draft for a different basis.
    mutating func remaining(after action: String, project: WatchValue) throws -> Data? {
        let submitted: [String]
        switch action {
        case "save_identity": submitted = ["name", "key_prefix", "icon", "accent"]
        case "save_defaults": submitted = ["capture_defaults", "default_view", "alert_override", "work_health_settings"]
        case "save_context": submitted = ["brief", "pinned_decisions"]
        case "apply_workflow": submitted = ["policy"]
        case "save_status", "retire_status", "save_tag", "retire_tag": taxon = nil; submitted = []
        default: submitted = []
        }
        for key in submitted { fields[key] = nil }
        let latest = try Self.baselines(project, keys: fields.keys)
        if latest.allSatisfy({ original[$0.key] == $0.value }) { revision = try project.requiredRevision() }
        return try content()
    }

    func restore(into editor: inout ProjectEditor) throws {
        let latest = try Self.baselines(editor.project, keys: fields.keys)
        guard revision == editor.basis.revision, latest.allSatisfy({ original[$0.key] == $0.value }) else {
            throw ClientError.stale
        }
        let values = WatchValue.object(editor.project.fields.merging(fields) { _, draft in draft })
        guard values["policy"]["agent_rule_changes"] == editor.project["policy"]["agent_rule_changes"] else {
            throw ClientError.stale
        }
        editor.identity = .init(values)
        editor.context = .init(values)
        editor.pinIndex = min(pin, max(0, editor.context.decisions.count - 1))
        editor.defaults = .init(values)
        editor.policy.draft = .init(values["policy"])
        editor.policy.draft.mode = mode
        editor.policy.kind = kind
        editor.section = section
        editor.taxa = TaxonEditor(kind: section == .tags ? .tag : .status)
        if let taxon { editor.taxa = try taxon.restore(in: editor.taxonomy) }
    }
}

struct SettingsAction: Codable {
    let name: String
    let draftDigest: String?
}

extension ProjectEditor {
    func unfinishedEdit(before name: String) -> String? {
        if name == "change_rule", policy.draft.wire != project["policy"] {
            return "Finish your workflow changes before changing access."
        }
        let other = taxa.kind == .tag ? "show_statuses" : "show_tags"
        let retiring = ["preview_retirement", "retire_tag"].contains(name)
        if (name == other || retiring) && taxa.hasEdits {
            return "Save or cancel your \(taxa.kind.rawValue) edits before continuing."
        }
        return nil
    }
}

extension TaxonEditor {
    var hasEdits: Bool {
        guard let selection else {
            let empty = TaxonEditor(kind: kind)
            return adding && (name != empty.name || color != empty.color || order != empty.order || category != empty.category)
        }
        return selection.name != name || color != (selection.record.text("color") ?? "teal") ||
            order != String(selection.record["sort_order"].integer ?? 0)
    }
}

struct TaxonDraft: Codable {
    let status: Bool
    let row: WatchValue?
    let name: String
    let order: String
    let color: String
    let category: String

    init?(_ editor: TaxonEditor) {
        guard editor.hasEdits else { return nil }
        status = editor.kind == .status
        row = editor.selection?.record
        name = editor.name
        order = editor.order
        color = editor.color
        category = editor.category
    }

    func restore(in taxonomy: ProjectTaxonomySnapshot) throws -> TaxonEditor {
        var editor = TaxonEditor(kind: status ? .status : .tag)
        if let row {
            guard let selected = taxonomy.rows(editor.kind).first(where: { $0.record == row }) else { throw ClientError.stale }
            editor.selection = selected
        } else { editor.adding = true }
        editor.name = name
        editor.order = order
        editor.color = color
        editor.category = category
        return editor
    }
}
