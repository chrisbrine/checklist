import ChecklistGroups
import ChecklistStyle
import ChecklistTransport
import ChecklistTrustedControls
import SwiftUI

/// Hosts native Triage orchestration instruction preparation for the shared page (row 110 & 433a2d86).
/// Opening reads scope only — never writes to the pasteboard and never signs a server command.
struct TriageOrchestrationPanelView: View {
    let group: GroupRecord
    let gateway: GroupGateway

    @State private var chosen: TriageNativeAction?

    private var orchestration: TriageOrchestration? { TriageOrchestration(group) }
    private var availableActions: [TriageNativeAction] { orchestration?.actions ?? [] }

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            if let orchestration {
                orchestrationBody(orchestration)
            } else {
                Text("Orchestration state is unavailable for this Triage.")
                    .checklistFont(.callout)
                    .foregroundStyle(Color.checklistSecondaryText)
            }
        }
    }

    @ViewBuilder private func orchestrationBody(_ orchestration: TriageOrchestration) -> some View {
        header(orchestration)
        if let activeAction = chosen ?? availableActions.first,
           let request = try? TriageNativeRequest(group, action: activeAction) {
            if availableActions.count > 1 { actionPicker(selected: activeAction) }
            TriageOrchestrationSheet(request: request, gateway: gateway, title: group.title)
                .id(activeAction)
        } else {
            Text("No orchestration instruction is available for this Triage state.")
                .checklistFont(.callout)
                .foregroundStyle(Color.checklistSecondaryText)
        }
    }

    private func header(_ orchestration: TriageOrchestration) -> some View {
        VStack(alignment: .leading, spacing: Spacing.compact) {
            Text(group.title).checklistFont(.bodyStrong)
            Text("State: \(orchestration.stateLabel)")
                .checklistFont(.caption)
                .foregroundStyle(Color.checklistSecondaryText)
            if let progress = group.value["orchestration"].text("progress") {
                Text(progress).checklistFont(.callout)
            }
        }
    }

    private func actionPicker(selected: TriageNativeAction) -> some View {
        Picker("Action", selection: Binding(
            get: { selected },
            set: { chosen = $0 }
        )) {
            ForEach(availableActions) { action in
                Text(action.title).tag(action)
            }
        }
        .pickerStyle(.segmented)
    }
}
