import ChecklistOwner
import ChecklistStyle
import SwiftUI

package struct WorkReviewRequirementsSummary: View {
    let policy: WatchValue?
    let kind: String?
    let edit: (() -> Void)?

    package init(policy: WatchValue?, kind: String?, edit: (() -> Void)?) {
        (self.policy, self.kind, self.edit) = (policy, kind, edit)
    }

    package var body: some View {
        section("Review requirements") {
            if let policy { effectiveRequirements(policy["review_requirements"]) }
            else { Text("Project review requirements are unavailable.").foregroundStyle(.secondary).checklistFont(.caption) }
            if let edit { Button("Edit project review requirements…", action: edit) }
        }
    }

    @ViewBuilder private func effectiveRequirements(_ rules: WatchValue) -> some View {
        let override = kind.flatMap { rules["kind_overrides"][$0].fields.isEmpty ? nil : rules["kind_overrides"][$0] }
        let rule = override ?? rules["default"]
        if !rule.fields.isEmpty { WorkReviewRequirementRule(rule: rule) }
        else {
            Text("Reviewers assess the ticket acceptance and applicable project requirements.")
                .foregroundStyle(.secondary).checklistFont(.caption)
        }
    }

}

struct WorkReviewRequirementRule: View {
    let rule: WatchValue

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            ForEach(rule["checks"].array.compactMap(WorkReviewRecord.init)) { check in
                if let text = check.raw.text("text") { Label(text, systemImage: "checkmark").checklistFont(.caption) }
            }
            WorkRecordFacts(value: rule, keys: ["reject_bar"])
            let classes = rule["required_evidence_types"].array.compactMap(\.string)
            if !classes.isEmpty {
                LabeledContent("Required evidence", value: classes.map(\.workLabel).joined(separator: ", "))
                    .checklistFont(.caption)
            }
        }
    }
}

struct WorkReviewAppliedRequirements: View {
    let title: String
    let snapshot: WatchValue

    var body: some View {
        if !snapshot["requirement"].fields.isEmpty {
            DisclosureGroup(title) {
                WorkReviewRequirementRule(rule: snapshot["requirement"])
                WorkRecordFacts(value: snapshot, keys: ["policy_revision", "task_kind", "sha256"])
            }
        }
    }
}
