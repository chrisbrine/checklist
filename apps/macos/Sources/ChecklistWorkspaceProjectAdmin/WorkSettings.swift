import ChecklistProjectSettings
import ChecklistTransport
import Foundation

extension ProjectEditor {
    var contextGroups: [SettingsGroup] {
        var groups = briefParts.enumerated().map { index, part in
            SettingsGroup(index == 0 ? "Project brief" : "Brief continued", draft: "edit_context_\(index)",
                          fields: [.init("brief", "Brief", part, 32_768, kind: "long")])
        }
        let pins = context.decisions
        var actions: [SettingsControl] = []
        if pinIndex > 0 { actions.append(.init("earlier_pin", "Previous decision")) }
        if pinIndex + 1 < pins.count { actions.append(.init("later_pin", "Next decision")) }
        if pins.count < 25 { actions.append(.init("add_pin", "Add pinned decision")) }
        if pins.indices.contains(pinIndex) {
            let pin = pins[pinIndex]
            var fields = [SettingsField("title", "Title (optional)", pin.title),
                          .init("body", "Decision", pin.body, 4_000, kind: "long")]
            fields += projectTicketKinds.map { .check($0, $0.capitalized, pin.kinds.contains($0)) }
            actions.append(.init("remove_pin", "Remove decision", "danger"))
            groups.append(.init("Decision \(pinIndex + 1) of \(pins.count)", detail: "Leave all types unchecked to include every ticket.",
                                draft: "edit_pin", fields: fields, actions: actions))
        } else {
            groups.append(.init("No pinned decisions", actions: actions))
        }
        groups[0].actions = [.init("save_context", "Save context", "primary")]
        return groups
    }

    private var briefParts: [String] {
        var result = [""]
        var count = 0
        for scalar in context.brief.unicodeScalars {
            if count + scalar.utf8.count > 32_768 {
                result.append("")
                count = 0
            }
            result[result.count - 1].unicodeScalars.append(scalar)
            count += scalar.utf8.count
        }
        if count == 32_768 && context.brief.utf8.count < 65_536 { result.append("") }
        return result
    }

    mutating func editContext(_ name: String, _ values: [String: String]) throws {
        if name == "edit_pin", context.decisions.indices.contains(pinIndex) {
            context.decisions[pinIndex].title = values.field("title")
            context.decisions[pinIndex].body = values.field("body")
            context.decisions[pinIndex].kinds = Set(projectTicketKinds.filter(values.checked))
        } else {
            var parts = briefParts
            guard let index = parts.indices.first(where: { "edit_context_\($0)" == name }) else { throw ClientError.stale }
            parts[index] = values.field("brief")
            let text = parts.joined()
            guard text.utf8.count <= 65_536 else { throw ClientError.invalidRequest }
            context.brief = text
        }
    }

    mutating func movePin(_ name: String) -> Bool {
        switch name {
        case "earlier_pin": pinIndex -= 1
        case "later_pin": pinIndex += 1
        case "add_pin":
            pinIndex = context.decisions.count
            context.decisions.append(.init(.null))
        case "remove_pin":
            context.decisions.remove(at: pinIndex)
            pinIndex = min(pinIndex, max(0, context.decisions.count - 1))
        default: return false
        }
        return true
    }

    var defaultGroups: [SettingsGroup] {
        let fields: [SettingsField] = [
            .select("kind", "Default ticket type", defaults.defaultKind, projectTicketKinds.filter(defaults.enabled.contains)),
            .select("group", "Group by", defaults.group, ["status", "epic", "none"]),
            .init("order", "Order by", defaults.order,
                  choices: [("manual", "Manual"), ("priority", "Priority"), ("updated_desc", "Recently updated")]),
            .init("alerts", "Desktop alerts", defaults.alerts,
                  choices: [("inherit", "Use app preference"), ("needs_you", "Actionable Needs You"), ("quiet", "Quiet")]),
            .check("health", "Check active work", defaults.healthEnabled),
            .init("idle", "Minutes without progress", String(defaults.inactivity), 5, kind: "number"),
            .init("grace", "Response grace in minutes", String(defaults.grace), 5, kind: "number")
        ]
        let capture = defaults.hints.map { hint in
            var inputs = [SettingsField("brief", "Brief hint", hint.brief, SettingsField.hintLimit),
                          .init("outcome", "Outcome hint", hint.outcome, SettingsField.hintLimit)]
            if hint.id != "work" { inputs.insert(.check("enabled", "Enabled", defaults.enabled.contains(hint.id)), at: 0) }
            return SettingsGroup(hint.id.capitalized, draft: "starter_" + hint.id, fields: inputs)
        }
        return [.init("Ticket defaults", draft: "edit_defaults", fields: fields,
                      actions: [.init("save_defaults", "Save defaults", "primary")])] + capture
    }

    mutating func editDefaults(_ name: String, _ values: [String: String]) throws {
        if let index = defaults.hints.firstIndex(where: { "starter_" + $0.id == name }) {
            let kind = defaults.hints[index].id
            defaults.setEnabled(kind, values.checked("enabled"))
            defaults.hints[index].brief = values.field("brief")
            defaults.hints[index].outcome = values.field("outcome")
            return
        }
        guard let idle = Int(values.field("idle")), let grace = Int(values.field("grace")),
              (1...10_080).contains(idle), (1...10_080).contains(grace) else { throw ClientError.invalidRequest }
        defaults.defaultKind = values.field("kind")
        defaults.alerts = values.field("alerts")
        defaults.group = values.field("group")
        defaults.order = values.field("order")
        defaults.healthEnabled = values.checked("health")
        defaults.inactivity = idle
        defaults.grace = grace
    }
}
