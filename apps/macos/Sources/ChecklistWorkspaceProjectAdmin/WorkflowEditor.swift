import ChecklistOwner
import ChecklistProjectSettings
import ChecklistTransport
import Foundation

struct WorkflowEditor {
    let originalRequirements: WatchValue?
    var draft: ProjectWorkflowDraft
    var preview: ProjectPolicyPreview?
    var reason = ""
    var kind: String?
    var page = 0

    init(_ policy: WatchValue) {
        originalRequirements = policy.fields["review_requirements"]
        draft = .init(policy)
    }

    var change: ProjectPolicyChange { .init(policy: draft.wire, mode: draft.mode) }

    func groups(revision: Int64) -> [SettingsGroup] {
        var result: [SettingsGroup] = []
        if let rule = draft.policy["agent_rule_changes"]?.string, ["allowed", "owner_only"].contains(rule) {
            let who = rule == "allowed" ? "Agents and owner" : "Owner only"
            result.append(.init("Agent rule changes", detail: "\(who) · Revision \(revision)",
                                actions: [.init("change_rule", "Change access…")]))
        }
        result.append(.init("Routing", draft: "edit_workflow", fields: routing))
        result.append(.init("Requirements", draft: "edit_gates", fields: gates))
        result.append(.init("Ticket type", draft: "select_kind", fields: [
            .select("kind", "Edit requirements for", kind ?? "project", ["project"] + projectTicketKinds)
        ]))
        if let kind {
            result.append(.init(kind.capitalized + " exceptions", draft: "edit_kind", fields: overrides(kind)))
        }
        result += reviewGroups
        result.append(.init("Apply changes", draft: "edit_mode", fields: [
            .init("mode", "Apply to", draft.mode, choices: [
                ("future_attempts", "Future attempts"), ("checkpoint_active", "Active work after a checkpoint")
            ])
        ], actions: [.init("preview_workflow", "Preview effects", "primary")]))
        if let preview, preview.draft == change { result += impact(preview.data) }
        return result
    }

    private var routing: [SettingsField] {
        let preset = draft.policy["routing_preset"]?.string ?? "shared"
        let choices = [("shared", "Shared work"), ("claude_coordinates", "Claude coordinates"), ("codex_led", "Codex leads")]
        let providers = ProjectWorkflowDraft.providers.map { id in
            SettingsField.check(id, id.capitalized + " participates", draft.enabledProviders.contains(id))
        }
        return [.init("preset", "Routing preset", preset, choices: choices)] + providers + roles(nil)
    }

    private func roles(_ kind: String?) -> [SettingsField] {
        let inherit = kind == nil ? [] : [("inherit", "Inherit project")]
        let choices = inherit + [("shared", "Shared")] + draft.enabledProviders.map { ($0, $0.capitalized + " only") }
        return ProjectWorkflowDraft.roles.map { label, role in
            .init(role, label, draft.roleChoice(role, kind: kind), choices: choices)
        }
    }

    private var gates: [SettingsField] {
        let choices = [("complete_passing_independently", "Complete each passing ticket"),
                       ("hold_passing_for_batch", "Hold passing tickets for the batch")]
        return checks(draft.policy) + [
            .check("human", "Allow recorded decisions on human assignments", draft.policy["allow_human_decision_evidence"]?.bool == true),
            .init("batch", "Passing reviews", draft.policy["review_batch_policy"]?.string ?? choices[0].0, choices: choices)
        ]
    }

    private func checks(_ fields: [String: WatchValue]) -> [SettingsField] {
        let list = fields["required_gates"]?.array ?? []
        return [.check("review", "Require independent review", list.contains(.string("review"))),
                .check("human_approval", "Require owner approval", list.contains(.string("human_approval")))]
    }

    private func overrides(_ kind: String) -> [SettingsField] {
        let fields = draft.kindFields(kind)
        let override = fields["required_gates"] != nil
        let human = fields["allow_human_decision_evidence"]?.bool.map { $0 ? "allow" : "artifact" } ?? "inherit"
        let choices = [("inherit", "Inherit project"), ("allow", "Allow on human assignments"), ("artifact", "Question answers only")]
        return roles(kind) + [.check("override", "Override completion gates", override),
                              .init("human", "Human decision evidence", human, choices: choices)] +
            (override ? checks(fields) : [])
    }

    mutating func edit(_ name: String, _ values: [String: String]) throws {
        switch name {
        case "edit_reason":
            reason = values.field("reason")
            return
        case "select_kind":
            kind = values.field("kind") == "project" ? nil : values.field("kind")
            return
        case "edit_workflow": try route(values)
        case "edit_gates":
            draft.policy["required_gates"] = updatedGates(values, draft.policy)
            draft.policy["allow_human_decision_evidence"] = .boolean(values.checked("human"))
            draft.policy["review_batch_policy"] = .string(values.field("batch"))
        case "edit_kind": try updateKind(values)
        case "edit_mode": draft.mode = values.field("mode")
        case "edit_review": editReview(values)
        default: throw ClientError.invalidRequest
        }
        invalidate()
    }

    mutating func invalidate() {
        preview = nil
        reason = ""
        page = 0
    }

    private func updatedGates(_ values: [String: String], _ fields: [String: WatchValue]) -> WatchValue {
        let known = ["review", "human_approval"]
        let others = fields["required_gates"]?.array.filter { !known.contains($0.string ?? "") } ?? []
        return .array(others + known.filter(values.checked).map(WatchValue.string))
    }

    private mutating func route(_ values: [String: String]) throws {
        let providers = ProjectWorkflowDraft.providers.filter(values.checked)
        guard !providers.isEmpty else { throw ClientError.invalidRequest }
        let old = draft
        for id in providers where !draft.enabledProviders.contains(id) { draft.setProvider(id, enabled: true) }
        for id in draft.enabledProviders where !providers.contains(id) { draft.setProvider(id, enabled: false) }
        let preset = values.field("preset")
        if preset != (old.policy["routing_preset"]?.string ?? "shared") { draft.setPreset(preset) }
        for (_, role) in ProjectWorkflowDraft.roles where old.roleChoice(role) != values.field(role) {
            let chosen = values.field(role)
            guard chosen == "shared" || providers.contains(chosen) else { throw ClientError.invalidRequest }
            draft.setRole(role, choice: chosen)
        }
    }

    private mutating func updateKind(_ values: [String: String]) throws {
        guard let kind else { throw ClientError.invalidRequest }
        for (_, role) in ProjectWorkflowDraft.roles where draft.roleChoice(role, kind: kind) != values.field(role) {
            draft.setRole(role, choice: values.field(role), kind: kind)
        }
        var fields = draft.kindFields(kind)
        if values.checked("override") {
            fields["required_gates"] = fields["required_gates"] == nil ?
                (draft.policy["required_gates"] ?? .array([])) : updatedGates(values, fields)
        } else { fields["required_gates"] = nil }
        let human = values.field("human")
        fields["allow_human_decision_evidence"] = human == "inherit" ? nil : .boolean(human == "allow")
        draft.setKind(kind, fields: fields)
    }

    private func impact(_ data: WatchValue) -> [SettingsGroup] {
        let tickets = data["affected_tasks"].array
        let attempts = data["active_rounds"].array
        let removals = attempts.filter { $0["authority_revoked"].bool == true }.count
        var lines = ["\(tickets.count) affected tickets · \(attempts.count) active attempts · \(removals) authority removals"]
        if let warning = data.text("warning") { lines.append(warning) }
        for item in tickets.dropFirst(page * 20).prefix(20) {
            let before = gateNames(item["before_gates"])
            lines.append("\(item.text("key", "title") ?? "Ticket") · \(before) → \(gateNames(item["after_gates"]))")
        }
        var actions: [SettingsControl] = []
        if page > 0 { actions.append(.init("earlier_effects", "Previous tickets")) }
        if (page + 1) * 20 < tickets.count { actions.append(.init("later_effects", "Next tickets")) }
        actions.append(.init("apply_workflow", "Apply workflow…", "primary"))
        return [.init("Preview", detail: lines.joined(separator: "\n"), draft: "edit_reason",
                      fields: [.init("reason", "Reason for this change", reason, 2_000, kind: "long")], actions: actions)]
    }

    private func gateNames(_ value: WatchValue) -> String {
        let names = value.array.compactMap(\.string).map { $0.replacingOccurrences(of: "_", with: " ") }
        return names.isEmpty ? "No gates" : names.joined(separator: ", ")
    }
}
