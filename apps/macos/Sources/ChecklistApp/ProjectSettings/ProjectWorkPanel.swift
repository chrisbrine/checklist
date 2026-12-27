import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

package let projectTicketKinds = ["work", "bug", "asset", "playtest", "question"]

enum ProjectWorkSection: String, CaseIterable {
    case context = "Context"
    case defaults = "Defaults"
    case workflow = "Workflow"
    case integrations = "Integrations"
}

package extension EnvironmentValues {
    @Entry var projectIntegrations: ProjectIntegrationsContent? = nil
}

package struct ProjectIntegrationsContent: Equatable {
    private let refreshID: UUID
    let render: @MainActor (WatchValue, ChecklistClient) -> AnyView

    package init(refreshID: UUID, render: @MainActor @escaping (WatchValue, ChecklistClient) -> AnyView) {
        self.refreshID = refreshID
        self.render = render
    }

    package static func == (lhs: Self, rhs: Self) -> Bool { lhs.refreshID == rhs.refreshID }
}

struct ProjectWorkPanel: View {
    let access: ProjectPanelAccess
    @Environment(\.projectIntegrations) private var integrations
    @State private var page: ProjectWorkSection

    init(access: ProjectPanelAccess, initialPage: ProjectWorkSection = .context) {
        self.access = access
        _page = State(initialValue: initialPage)
    }

    var body: some View {
        Picker("Work settings", selection: $page) {
            ForEach(ProjectWorkSection.allCases, id: \.self) { Text($0.rawValue).tag($0) }
        }
        .pickerStyle(.segmented)
        .labelsHidden()
        switch page {
        case .context: ProjectContextPanel(access: access)
        case .defaults: ProjectDefaultsPanel(access: access)
        case .workflow: ProjectWorkflowPanel(access: access)
        case .integrations:
            if let integrations, let client = access.client, let id = access.project["id"].string, !id.isEmpty {
                integrations.render(access.project, client)
                    .id(id)
                    .id(ObjectIdentifier(client))
                    .disabled(access.operation.blocked)
            } else {
                Text("Connect this Mac to Checklist to manage project integrations.").foregroundStyle(.secondary)
            }
        }
    }
}

package struct ProjectDefaultsDraft: Equatable {
    package struct Hint: Equatable, Identifiable {
        package let id: String
        package var brief: String
        package var outcome: String

        var fields: [String: WatchValue] {
            var fields: [String: WatchValue] = ["kind": .string(id)]
            if !brief.isEmpty { fields["brief_hint"] = .string(brief) }
            if !outcome.isEmpty { fields["outcome_hint"] = .string(outcome) }
            return fields
        }
    }

    package var enabled: Set<String>
    package var defaultKind: String
    package var hints: [Hint]
    package var group: String
    package var order: String
    package var alerts: String
    package var healthEnabled: Bool
    package var inactivity: Int
    package var grace: Int

    package init(_ project: WatchValue) {
        let capture = project["capture_defaults"]
        enabled = Set(capture["enabled_kinds"].array.compactMap(\.string))
        if capture["enabled_kinds"] == .null { enabled = Set(projectTicketKinds) }
        enabled.insert("work")
        defaultKind = capture["default_kind"].string ?? "work"
        hints = projectTicketKinds.map { kind in
            let row = capture["starter_overrides"].array.first { $0["kind"].string == kind }
            return Hint(id: kind, brief: row?["brief_hint"].string ?? "", outcome: row?["outcome_hint"].string ?? "")
        }
        group = project["default_view"]["group_by"].string ?? "status"
        order = project["default_view"]["order_by"].string ?? "manual"
        alerts = project["alert_override"].string ?? "inherit"
        let health = project["work_health_settings"]
        healthEnabled = health["enabled"].bool ?? true
        inactivity = Int(health["inactivity_minutes"].integer ?? 20)
        grace = Int(health["response_grace_minutes"].integer ?? 20)
    }

    package mutating func setEnabled(_ kind: String, _ value: Bool) {
        guard kind != "work" else { return }
        if value { enabled.insert(kind) }
        else {
            enabled.remove(kind)
            if defaultKind == kind { defaultKind = "work" }
        }
    }

    private var capture: WatchValue {
        .object(["enabled_kinds": .array(projectTicketKinds.filter(enabled.contains).map(WatchValue.string)),
                 "default_kind": .string(defaultKind),
                 "starter_overrides": .array(hints.map(\.fields).filter { $0.count > 1 }.map(WatchValue.object))])
    }

    private var defaultView: WatchValue {
        .object(["group_by": .string(group), "order_by": .string(order)])
    }

    private var health: WatchValue {
        .object(["enabled": .boolean(healthEnabled), "inactivity_minutes": .integer(Int64(inactivity)),
                 "response_grace_minutes": .integer(Int64(grace))])
    }

    package func edits(from observed: Self) -> [String: WatchValue] {
        var fields: [String: WatchValue] = [:]
        if capture != observed.capture { fields["capture_defaults"] = capture }
        if defaultView != observed.defaultView { fields["default_view"] = defaultView }
        if alerts != observed.alerts { fields["alert_override"] = .string(alerts) }
        if health != observed.health { fields["work_health_settings"] = health }
        return fields
    }
}

private struct ProjectDefaultsPanel: View {
    let access: ProjectPanelAccess
    @State private var draft: ProjectDefaultsDraft

    init(access: ProjectPanelAccess) {
        self.access = access
        _draft = State(initialValue: ProjectDefaultsDraft(access.project))
    }

    var body: some View {
        section("Capture defaults") {
            ForEach($draft.hints) { $hint in
                Toggle(hint.id.capitalized, isOn: enabled(hint.id))
                    .disabled(hint.id == "work")
                TextField("Brief hint", text: $hint.brief)
                TextField("Outcome hint", text: $hint.outcome)
            }
            Picker("Default ticket type", selection: $draft.defaultKind) {
                ForEach(projectTicketKinds.filter(draft.enabled.contains), id: \.self) { Text($0.capitalized).tag($0) }
            }
        }.disabled(!access.writable)
        section("Ticket layout and alerts") {
            ProjectStringPicker(title: "Group by", value: $draft.group, options: [
                ("Status", "status"), ("Epic", "epic"), ("None", "none")
            ])
            ProjectStringPicker(title: "Order by", value: $draft.order, options: [
                ("Manual", "manual"), ("Priority", "priority"), ("Recently updated", "updated_desc")
            ])
            ProjectStringPicker(title: "Desktop alerts", value: $draft.alerts, options: [
                ("Inherit app preference", "inherit"), ("Actionable Needs You", "needs_you"), ("Quiet", "quiet")
            ])
        }.disabled(!access.writable)
        section("Active work health") {
            Toggle("Check active work", isOn: $draft.healthEnabled)
            Stepper("Ask after \(draft.inactivity) minutes without progress", value: $draft.inactivity, in: 1...10080)
            Stepper("Response grace: \(draft.grace) minutes", value: $draft.grace, in: 1...10080)
            Button("Save project defaults", action: save)
                .disabled(draft == ProjectDefaultsDraft(access.project))
        }.disabled(!access.writable)
    }

    private func enabled(_ kind: String) -> Binding<Bool> {
        Binding(get: { draft.enabled.contains(kind) }, set: { draft.setEnabled(kind, $0) })
    }

    private func save() {
        guard access.writable, let basis = access.reference else { return }
        let changes = draft.edits(from: .init(access.project))
        guard !changes.isEmpty else { return }
        access.submit(.edit(basis, changes))
    }
}

struct ProjectStringPicker: View {
    let title: String
    @Binding var value: String
    let options: [(String, String)]

    var body: some View {
        Picker(title, selection: $value) {
            if !options.contains(where: { $0.1 == value }) { Text(value).tag(value) }
            ForEach(options, id: \.1) { label, tag in Text(label).tag(tag) }
        }
    }
}
