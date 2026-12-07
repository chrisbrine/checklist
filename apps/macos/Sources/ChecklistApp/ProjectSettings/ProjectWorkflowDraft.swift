import ChecklistOwner
import Foundation

struct ProjectWorkflowDraft {
    static let providers = ["codex", "claude"]
    static let roles = [("Coordinator", "coordinator"), ("Implementation", "implementer"), ("Independent review", "reviewer")]
    var policy: [String: WatchValue]
    var mode = "future_attempts"

    init(_ policy: WatchValue) { self.policy = policy.fields }

    var enabledProviders: [String] { policy["allowed_providers"]?.array.compactMap(\.string) ?? Self.providers }

    var wire: WatchValue { .object(policy) }

    mutating func setPreset(_ preset: String) {
        policy["routing_preset"] = .string(preset)
        for (_, role) in Self.roles {
            let preferred: String? = switch (role, preset) {
            case ("implementer", "codex_led"), ("implementer", "claude_coordinates"), ("coordinator", "codex_led"): "codex"
            case ("coordinator", "claude_coordinates"): "claude"
            default: nil
            }
            setRole(role, choice: preferred.flatMap { enabledProviders.contains($0) ? $0 : nil } ?? "shared")
        }
    }

    mutating func setProvider(_ id: String, enabled: Bool) {
        let providers = Set(enabledProviders)
        let updated = enabled ? providers.union([id]) : providers.subtracting([id])
        guard !updated.isEmpty else { return }
        policy["allowed_providers"] = .array(Self.providers.filter(updated.contains).map(WatchValue.string))
        policy["roles"] = adjustedRoles(policy["roles"])
        if let overrides = policy["task_kind_overrides"] {
            policy["task_kind_overrides"] = .array(overrides.array.map { row in
                var fields = row.fields
                if let roles = fields["roles"] { fields["roles"] = adjustedRoles(roles) }
                return .object(fields)
            })
        }
    }

    private func adjustedRoles(_ record: WatchValue?) -> WatchValue {
        .object((record?.fields ?? [:]).mapValues { role in
            var result = role.fields
            let allowed = role["providers"].array.compactMap(\.string).filter(enabledProviders.contains)
            let selected = allowed.isEmpty ? enabledProviders : allowed
            result["providers"] = .array(selected.map(WatchValue.string))
            if let preferred = role["preferred_provider"].string, !selected.contains(preferred) {
                result["preferred_provider"] = nil
            }
            return .object(result)
        })
    }

    func roleChoice(_ role: String, kind: String? = nil) -> String {
        let roles = kind.map { kindFields($0)["roles"] } ?? policy["roles"]
        let rule = roles?[role] ?? .null
        if rule == .null { return kind == nil ? "shared" : "inherit" }
        let enabled = rule["providers"].array.compactMap(\.string)
        return enabled.count == 1 ? enabled[0] : "shared"
    }

    mutating func setRole(_ role: String, choice: String, kind: String? = nil) {
        var fields = kind.map { kindFields($0) } ?? policy
        var rules = fields["roles"]?.fields ?? [:]
        if choice == "inherit" {
            rules[role] = nil
        } else {
            var rule = rules[role]?.fields ?? [:]
            let providers = choice == "shared" ? enabledProviders : [choice]
            rule["providers"] = .array(providers.map(WatchValue.string))
            rule["preferred_provider"] = choice == "shared" ? nil : .string(choice)
            rules[role] = .object(rule)
        }
        fields["roles"] = rules.isEmpty ? nil : .object(rules)
        if let kind { setKind(kind, fields: fields) } else { policy = fields }
    }

    func kindFields(_ kind: String) -> [String: WatchValue] {
        policy["task_kind_overrides"]?.array.first { $0["kind"].string == kind }?.fields ?? [:]
    }

    mutating func setKind(_ kind: String, fields: [String: WatchValue]) {
        var row = fields
        row["kind"] = .string(kind)
        var overrides = policy["task_kind_overrides"]?.array ?? []
        if let index = overrides.firstIndex(where: { $0["kind"].string == kind }) {
            if row.count == 1 { overrides.remove(at: index) } else { overrides[index] = .object(row) }
        } else if row.count > 1 {
            overrides.append(.object(row))
        }
        policy["task_kind_overrides"] = .array(overrides)
    }
}
