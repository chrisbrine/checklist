import ChecklistOwner
import ChecklistStyle
import SwiftUI

struct ProjectReviewRequirements: View {
    @Binding var value: WatchValue

    var body: some View {
        DisclosureGroup("Review requirements") {
            Toggle("Customize default requirements", isOn: enabled(nil))
            if rule(nil) != .null { ProjectReviewRuleFields(rule: editedRule(nil)) }
            ForEach(projectTicketKinds, id: \.self, content: kindEditor)
            Text("New reviews use the current requirements. Active reviews keep their recorded requirements.")
                .foregroundStyle(Color.checklistSecondaryText)
        }
    }

    @ViewBuilder
    private func kindEditor(_ kind: String) -> some View {
        Toggle("Customize " + kind.capitalized + " requirements", isOn: enabled(kind))
        if rule(kind) != .null { ProjectReviewRuleFields(rule: editedRule(kind)) }
    }

    private func rule(_ kind: String?) -> WatchValue {
        guard let kind else { return value["default"] }
        return value["kind_overrides"].array.first { $0["kind"].string == kind }?["requirement"] ?? .null
    }

    private func enabled(_ kind: String?) -> Binding<Bool> {
        Binding(get: { rule(kind) != .null }, set: { enabled in
            let inherited = rule(nil)
            set(kind, rule: enabled ? (inherited == .null ? Self.genericRule : inherited) : .null)
        })
    }

    private func editedRule(_ kind: String?) -> Binding<WatchValue> {
        Binding(get: { rule(kind) }, set: { set(kind, rule: $0) })
    }

    private func set(_ kind: String?, rule: WatchValue) {
        var config = value.fields
        if let kind {
            var rows = value["kind_overrides"].array.filter { $0["kind"].string != kind }
            if rule != .null { rows.append(.object(["kind": .string(kind), "requirement": rule])) }
            config["kind_overrides"] = .array(rows)
        } else {
            config["default"] = rule == .null ? nil : rule
        }
        value = .object(config)
    }

    private static var genericRule: WatchValue {
        .object([
            "checks": .array([.object([
                "id": .string("acceptance"), "text": .string("Assess each applicable acceptance requirement.")
            ])]),
            "reject_bar": .string("Reject unmet requirements. Report blocked if required evidence is unavailable."),
            "required_evidence_types": .array([])
        ])
    }
}

private struct ProjectReviewRuleFields: View {
    @Binding var rule: WatchValue

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            ForEach(checkIDs, id: \.opaqueID, content: checkEditor)
            Button("Add review check", action: add).disabled(rule["checks"].array.count >= 20)
            TextField("Reject or block when", text: Binding(
                get: { rule["reject_bar"].string ?? "" },
                set: { set("reject_bar", .string($0)) }
            ), axis: .vertical).lineLimit(2...5)
            ForEach(Self.evidence, id: \.1) { label, key in
                Toggle(label, isOn: evidenceType(key)).toggleStyle(.checkbox)
            }
        }
        .textFieldStyle(.roundedBorder)
        .checklistCard(padding: Spacing.control)
    }

    private static let evidence = [
        ("Reviewer report", "reviewer_report"), ("Captured source", "source_capture"),
        ("Image", "image"), ("Text record", "text_record")
    ]

    private func set(_ key: String, _ value: WatchValue) {
        var fields = rule.fields
        fields[key] = value
        rule = .object(fields)
    }

    private var checkIDs: [String] { rule["checks"].array.compactMap { $0["id"].string } }

    private func checkEditor(_ id: String) -> some View {
        HStack {
            TextField("Review check", text: checkText(id), axis: .vertical)
            Button("Remove", role: .destructive) { remove(id) }
        }
    }

    private func add() {
        let item: WatchValue = .object(["id": .string(UUID().uuidString.lowercased()), "text": .string("")])
        set("checks", .array(rule["checks"].array + [item]))
    }

    private func remove(_ id: String) {
        set("checks", .array(rule["checks"].array.filter { $0["id"].string.opaqueID != id.opaqueID }))
    }

    private func checkText(_ id: String) -> Binding<String> {
        Binding(get: {
            rule["checks"].array.first { $0["id"].string.opaqueID == id.opaqueID }?["text"].string ?? ""
        }, set: { text in
            let checks = rule["checks"].array.map { row in
                row["id"].string.opaqueID == id.opaqueID ? .object(["id": .string(id), "text": .string(text)]) : row
            }
            set("checks", .array(checks))
        })
    }

    private func evidenceType(_ type: String) -> Binding<Bool> {
        Binding(get: { rule["required_evidence_types"].array.contains(.string(type)) }, set: { enabled in
            var current = rule["required_evidence_types"].array.filter { $0 != .string(type) }
            if enabled { current.append(.string(type)) }
            set("required_evidence_types", .array(current))
        })
    }
}
