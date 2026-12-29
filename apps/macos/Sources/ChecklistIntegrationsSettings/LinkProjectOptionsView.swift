import ChecklistIntegrations
import ChecklistStyle
import SwiftUI

/// Write-back, public-repo warning, activity notes, and check-after-save options for `LinkProjectSheet` (§2.5).
struct LinkProjectOptionsView: View {
    @Bindable var model: LinkProjectViewModel

    var body: some View {
        writeBackSection
        activitySection
    }

    @ViewBuilder private var writeBackSection: some View {
        let supportedActions = model.selectedProvider?.supportedActions ?? []
        if !supportedActions.isEmpty || model.selectedProvider?.capabilities.supportsWriteBack == true {
            Section("Updates to \(model.selectedProvider?.displayName ?? "external source")") {
                if let warningText = visibilityWarningText {
                    visibilityWarning(warningText)
                }
                ForEach(supportedActions) { action in
                    actionToggle(action)
                }
                if model.selectedProvider?.capabilities.comment == true {
                    commentStylePicker
                }
            }
        }
    }

    private var visibilityWarningText: String? {
        let noun = model.selectedProvider?.scopeNoun.singular ?? "repository"
        switch model.selectedScopeVisibility {
        case .public: return "This \(noun) is public. Anyone can read these comments."
        case .unknown: return "Visibility unknown. Treat comments as public."
        case .private: return nil
        }
    }

    private func visibilityWarning(_ text: String) -> some View {
        Label {
            Text(text).checklistFont(.caption).fixedSize(horizontal: false, vertical: true)
        } icon: {
            Image(systemName: "exclamationmark.triangle").foregroundStyle(StatusPillColors.foreground(category: "blocked"))
        }
    }

    private func actionToggle(_ action: ProviderActionSpec) -> some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            Toggle(action.label, isOn: actionBinding(action))
            if !action.help.isEmpty {
                Text(action.help).checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            }
        }
    }

    private var commentStylePicker: some View {
        Picker("Comment text", selection: $model.writeBack.commentStyle) {
            Text("Agent’s public note, or fixed text").tag(WriteBackCommentStyle.agentNoteOrFixed)
            Text("Fixed text only").tag(WriteBackCommentStyle.fixedOnly)
        }
    }

    private var activitySection: some View {
        let itemSingular = model.selectedProvider?.itemNoun.singular ?? "issue"
        return Section("Activity") {
            Toggle("Add a note to the ticket when the \(itemSingular) changes", isOn: $model.activityNotesEnabled)
            if !model.isEditing { Toggle("Check now after saving", isOn: $model.checkNowAfterSaving) }
        }
    }

    private func actionBinding(_ action: ProviderActionSpec) -> Binding<Bool> {
        Binding(
            get: { model.writeBack.isEnabled(actionID: action.id, defaultEnabled: action.defaultEnabled) },
            set: { model.writeBack.setEnabled($0, actionID: action.id) }
        )
    }
}
