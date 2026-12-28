import ChecklistOwner
import ChecklistTransport
import SwiftUI

package let projectTicketKinds = ["work", "bug", "asset", "playtest", "question"]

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

struct ProjectIntegrationPane: View {
    let project: WatchValue
    let client: ChecklistClient?
    @Environment(\.projectIntegrations) private var integrations

    var body: some View {
        if let integrations, let client, let id = project["id"].string, !id.isEmpty {
            ScrollView {
                integrations.render(project, client)
                    .id(id)
                    .id(ObjectIdentifier(client))
            }
        } else {
            ContentUnavailableView("Integrations unavailable", systemImage: "puzzlepiece.extension",
                                   description: Text("Check your connection and integrations access."))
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
