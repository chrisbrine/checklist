import ChecklistOwner
import ChecklistProjectSettings
import ChecklistTransport
import Foundation

extension ProjectEditor {
    func command(_ name: String, over channel: ProjectSettingsClient) throws -> ProjectCommand {
        let result: ProjectCommand
        switch name {
        case "save_identity": result = try saveIdentity()
        case "save_defaults": result = try saveDefaults()
        case "save_context":
            guard let save = context.command(from: .init(project), basis: basis) else { throw ClientError.invalidRequest }
            result = save
        case "clear_image": result = .clearImage(basis)
        case "archive", "restore": result = .archive(basis, archived: !archived)
        case "change_rule": result = try ruleChange()
        default: result = try workflowOrTaxon(name, over: channel)
        }
        return guarded(result, over: channel)
    }

    private func saveIdentity() throws -> ProjectCommand {
        let fields = identity.edits(from: .init(project))
        guard identity.valid, !fields.isEmpty else { throw ClientError.invalidRequest }
        return .edit(basis, fields)
    }

    private func saveDefaults() throws -> ProjectCommand {
        let fields = defaults.edits(from: .init(project))
        guard !fields.isEmpty, defaults.enabled.contains(defaults.defaultKind),
              defaults.hints.allSatisfy({ $0.brief.utf8.count <= SettingsField.hintLimit &&
                  $0.outcome.utf8.count <= SettingsField.hintLimit }) else { throw ClientError.invalidRequest }
        return .edit(basis, fields)
    }

    private func ruleChange() throws -> ProjectCommand {
        guard let rule = project["policy"]["agent_rule_changes"].string, ["allowed", "owner_only"].contains(rule)
        else { throw ClientError.stale }
        return .changeAgentRule(basis, allow: rule == "owner_only")
    }

    private func workflowOrTaxon(_ name: String, over channel: ProjectSettingsClient) throws -> ProjectCommand {
        switch name {
        case "preview_workflow":
            guard policy.change.policy != project["policy"],
                  policy.change.policy["agent_rule_changes"] == project["policy"]["agent_rule_changes"] else {
                throw ClientError.invalidRequest
            }
            return policy.change.propose(basis)
        case "apply_workflow":
            let reason = policy.reason.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !reason.isEmpty, let preview = policy.preview else { throw ClientError.invalidRequest }
            return try preview.apply(basis, reason: reason, current: policy.change)
        case "save_status", "save_tag", "retire_status", "retire_tag":
            return try taxa.command(name, basis: basis, channel: channel)
        default: throw ClientError.invalidRequest
        }
    }

    private func guarded(_ command: ProjectCommand, over channel: ProjectSettingsClient) -> ProjectCommand {
        let previous = command.verifyExtra
        let expected = project
        let reference = basis
        var guarded = command
        guarded.verifyExtra = {
            try await previous()
            let fresh = try await channel.projectSettings(reference.project)
            guard fresh["id"].string.opaqueID == reference.project.opaqueID,
                  fresh["revision"].integer == reference.revision,
                  fresh["policy"] == expected["policy"], fresh["archived"] == expected["archived"],
                  fresh["workspace_binding"] == expected["workspace_binding"] else { throw ClientError.stale }
        }
        return guarded
    }

    func confirmText(for name: String) -> String {
        switch name {
        case "archive": return "Archived projects remain available to browse. Projects with active work or open owner requests cannot be archived."
        case "restore": return "This project will return to the active list."
        case "clear_image": return "Use the selected symbol and accent instead of the imported image."
        case "change_rule":
            return project["policy"]["agent_rule_changes"].string == "owner_only" ?
                "Allow agents to change project rules and settings?" : "Limit rule and settings changes to the owner?"
        case "retire_tag": return "Retire the tag “\(taxa.selection?.name ?? "")”?"
        case "retire_status": return retirementText
        case "save_context": return contextText
        case "preview_workflow", "apply_workflow": return workflowText
        default: return summary(display.groups)
        }
    }

    private var retirementText: String {
        guard let retirement = taxa.retirement else { return "" }
        let target = taxa.replacement.map { "Move \(retirement.tickets.count) tickets to “\($0.name)”." } ?? "No tickets to move."
        return (["Retire “\(retirement.status.name)”? " + target] + retirement.tickets.map { $0.key + " · " + $0.title })
            .joined(separator: "\n")
    }

    private var contextText: String {
        let pins = context.decisions.map { pin in
            let kinds = pin.kinds.isEmpty ? "All types" : pin.kinds.sorted().joined(separator: ", ")
            return "\(pin.title) · \(kinds)\n\(pin.body)"
        }
        return ([context.brief, "\(pins.count) pinned decisions"] + pins).joined(separator: "\n\n")
    }

    private var workflowText: String {
        var result = [summary(display.groups)]
        for kind in [nil] + projectTicketKinds.map(Optional.some) where kind != policy.kind {
            var editor = policy
            editor.kind = kind
            let groups = editor.groups(revision: basis.revision).filter { ["edit_kind", "edit_review"].contains($0.draft ?? "") }
            result.append(summary(groups))
        }
        return result.joined(separator: "\n")
    }

    private func summary(_ groups: [SettingsGroup]) -> String {
        groups.map { group in
            let lines = group.fields.map { item in
                let choice = item.choices.first { $0.value == item.value }
                return item.label + " · " + (choice?.label ?? item.value)
            }
            return ([group.title] + [group.detail].compactMap { $0 } + lines).joined(separator: "\n")
        }.joined(separator: "\n\n")
    }
}

extension ProjectSettingsClient {
    // The settings projection only carries the trusted rule field. Resolve the rest of
    // the workflow and the archive flag from the same revision of the owner catalog.
    func projectSettings(_ id: String) async throws -> WatchValue {
        let settings = try await read("settings", project: id)
        let reference = try ProjectRevision(settings, project: id)
        let row = try await project(id)
        guard row["revision"].integer == reference.revision, row["archived"].bool != nil,
              row["policy"]["agent_rule_changes"] == settings["policy"]["agent_rule_changes"],
              row["policy_revision"] == settings["policy_revision"] else { throw ClientError.stale }
        var values = settings.fields
        values["archived"] = row["archived"]
        values["policy"] = row["policy"]
        return .object(values)
    }
}
