import ChecklistProjectSettings
import ChecklistTransport
import Foundation

extension WorkflowEditor {
    private var requirements: WatchValue { draft.policy["review_requirements"] ?? .null }

    private var rule: WatchValue {
        guard let kind else { return requirements["default"] }
        return requirements["kind_overrides"].array.first { $0["kind"].string == kind }?["requirement"] ?? .null
    }

    private var evidence: [(String, String)] {
        [("reviewer_report", "Reviewer report"), ("source_capture", "Captured source"),
         ("image", "Image"), ("text_record", "Text record")]
    }

    var reviewGroups: [SettingsGroup] {
        let title = (kind?.capitalized ?? "Project") + " review requirements"
        if rule == .null {
            return [.init(title, detail: kind == nil ? "Using standard checks" : "Using project checks",
                          actions: [.init("customize_checks", "Customize requirements")])]
        }
        let checks = rule["checks"].array
        var fields = checks.enumerated().map { index, check in
            SettingsField("check_\(index)", "Review check \(index + 1)", check["text"].string ?? "", 2_000, kind: "long")
        }
        fields.append(.init("reject", "Reject or block when", rule["reject_bar"].string ?? "", 4_000, kind: "long"))
        fields += evidence.map { key, label in .check(key, label, rule["required_evidence_types"].array.contains(.string(key))) }
        var actions = [SettingsControl("reset_checks", "Use inherited checks")]
        if checks.count < 20 { actions.append(.init("add_check", "Add review check")) }
        actions += checks.indices.map { .init("remove_check_\($0)", "Remove check \($0 + 1)") }
        return [.init(title, detail: "Active reviews keep their current requirements.", draft: "edit_review",
                      fields: fields, actions: actions)]
    }

    mutating func navigate(_ name: String) throws -> Bool {
        if name == "earlier_effects" { page -= 1; return true }
        if name == "later_effects" { page += 1; return true }
        var checks = rule["checks"].array
        switch name {
        case "customize_checks":
            let inherited = requirements["default"]
            setReview(inherited == .null ? .object([
                "checks": .array([newCheck("Assess each applicable acceptance requirement.")]),
                "reject_bar": .string("Reject unmet requirements. Report blocked if required evidence is unavailable."),
                "required_evidence_types": .array([])
            ]) : inherited)
        case "reset_checks": setReview(.null)
        case "add_check": replaceChecks(checks + [newCheck("")])
        default:
            guard let index = checks.indices.first(where: { "remove_check_\($0)" == name }) else { return false }
            checks.remove(at: index)
            replaceChecks(checks)
        }
        invalidate()
        return true
    }

    private func newCheck(_ text: String) -> WatchValue {
        .object(["id": .string(UUID().uuidString.lowercased()), "text": .string(text)])
    }

    private mutating func replaceChecks(_ checks: [WatchValue]) {
        var fields = rule.fields
        fields["checks"] = .array(checks)
        setReview(.object(fields))
    }

    mutating func editReview(_ values: [String: String]) {
        var fields = rule.fields
        fields["checks"] = .array(rule["checks"].array.enumerated().map { index, check in
            var updated = check.fields
            updated["text"] = .string(values.field("check_\(index)"))
            return .object(updated)
        })
        fields["reject_bar"] = .string(values.field("reject"))
        fields["required_evidence_types"] = .array(evidence.compactMap { key, _ in values.checked(key) ? .string(key) : nil })
        setReview(.object(fields))
    }

    private mutating func setReview(_ item: WatchValue) {
        var config = requirements.fields
        if let kind {
            var rows = requirements["kind_overrides"].array.filter { $0["kind"].string != kind }
            if item != .null { rows.append(.object(["kind": .string(kind), "requirement": item])) }
            // Removing a temporary override must not create a policy change
            // just because the server omitted an empty collection.
            let omitted = originalRequirements?.fields["kind_overrides"] == nil
            config["kind_overrides"] = rows.isEmpty && omitted ? nil : .array(rows)
        } else { config["default"] = item == .null ? nil : item }
        draft.policy["review_requirements"] = config.isEmpty && originalRequirements == nil ? nil : .object(config)
    }
}
