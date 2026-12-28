import ChecklistIntegrations
import ChecklistStyle
import SwiftUI

/// Single-screen Create / Edit Link sheet (§2.5, §D #21-#24, §F #29).
public struct LinkProjectSheet: View {
    @Bindable var model: LinkProjectViewModel
    let onSaved: (IntegrationLink) -> Void
    @Environment(\.dismiss) private var dismiss
    @FocusState private var searchFocused: Bool

    public init(model: LinkProjectViewModel, onSaved: @escaping (IntegrationLink) -> Void) {
        self.model = model; self.onSaved = onSaved
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            Text(model.isEditing ? "Edit link" : "Link external source").checklistFont(.title).accessibilityAddTraits(.isHeader)
            linkForm
            saveFeedbackBanner; footer
        }
        .padding(Spacing.section).frame(width: 600, height: 640)
        .accessibilityIdentifier("integrations.linkProjectSheet")
        .interactiveDismissDisabled(model.saving)
        .task { model.loadEpicsForSelectedProject() }
        .task(id: model.selectedConnectionID) { await model.loadOrganizations() }
        .task(id: model.selectedOrganizationID) { await model.loadScopes() }
        .onDisappear { model.cancelPendingWork() }
    }

    private var linkForm: some View {
        Form {
            targetSection
            if model.selectedOrganizationID != nil {
                suggestionsSection
                Section(scopeNounTitle) { scopePickerContent }
            }
            if model.selectedScope != nil {
                epicAndImportSection
                LinkProjectOptionsView(model: model)
            }
        }
        .formStyle(.grouped)
        .disabled(model.saving || model.uncertainSaveCommandID != nil)
    }

    @ViewBuilder private var saveFeedbackBanner: some View {
        if model.uncertainSaveCommandID != nil, let msg = model.saveError {
            HStack(spacing: Spacing.small) { Text(msg).checklistFont(.callout); Spacer(); Button("Check receipt", action: triggerReceiptCheck) }
                .checklistCard(padding: Spacing.control)
        } else if let error = model.saveError { OwnerIssueBanner(error) }
    }

    @ViewBuilder private var suggestionsSection: some View {
        if !model.visibleSuggestions.isEmpty {
            Section("Suggestions") { ForEach(model.visibleSuggestions) { suggestionRow($0) } }
        }
    }

    private func suggestionRow(_ suggestion: IntegrationSuggestion) -> some View {
        Button { model.applySuggestion(suggestion) } label: { suggestionLabel(suggestion) }
            .buttonStyle(.plain).disabled(suggestion.isAlreadyLinked)
    }

    private func suggestionLabel(_ suggestion: IntegrationSuggestion) -> some View {
        let headline = suggestion.projectName.map { "\(suggestion.scopeDisplay) → \($0)" } ?? suggestion.scopeDisplay
        return HStack {
            VStack(alignment: .leading, spacing: Spacing.tight) {
                Text(headline).checklistFont(.bodyStrong)
                if !suggestion.reason.isEmpty {
                    Text(IntegrationCopy.suggestionReasonText(suggestion.reason))
                        .checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
                }
            }
            Spacer()
            if let linked = suggestion.linkedProjectName {
                Text("Linked to \(linked)").checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            } else {
                Text("Use").checklistFont(.captionEmphasis).foregroundStyle(Color.checklistAccentText)
            }
        }
        .contentShape(Rectangle())
    }

    private var targetSection: some View {
        Section("Source") {
            LabeledContent("Checklist project", value: model.selectedProject?.name ?? "Project")
            if model.showsAccountPicker {
                accountPicker
                if model.selectedConnection != nil { organizationPicker }
            } else {
                LabeledContent("Account", value: model.selectedConnection?.accountDisplay ?? "Account")
                LabeledContent(scopeNounTitle, value: model.selectedScope?.displayName ?? "")
            }
        }
    }

    private var accountPicker: some View {
        Picker("Account", selection: Binding(get: { model.selectedConnectionID }, set: model.selectConnection)) {
            Text("Choose an account").tag(Optional<String>.none)
            ForEach(model.connections) { conn in
                let name = model.providers.first(where: { $0.id == conn.providerID })?.displayName ?? conn.providerID
                let host = conn.host.isEmpty ? "" : " · \(conn.host)"
                Text("\(name) · \(conn.accountDisplay)\(host)").tag(Optional(conn.id))
            }
        }
        .accessibilityIdentifier("integrations.link.accountPicker")
    }

    @ViewBuilder private var organizationPicker: some View {
        if !model.organizations.isEmpty {
            Picker(model.organizationLabel, selection: Binding(get: { model.selectedOrganizationID }, set: model.selectOrganization)) {
                Text("Choose an \(model.organizationLabel.lowercased())").tag(Optional<String>.none)
                ForEach(model.organizations) { item in
                    let name = item.displayName
                    Text(name.isEmpty || name == item.id ? item.id : "\(name) · \(item.id)").tag(Optional(item.id))
                }
            }
            .accessibilityIdentifier("integrations.link.organizationPicker")
        }
        if model.loadingOrganizations {
            ProgressView("Loading organizations…").controlSize(.small)
        } else if let error = model.organizationsError {
            OwnerIssueBanner(error) { loadOrganizations() }
        } else if model.nextOrganizationCursor != nil {
            Button(model.selectedProvider?.category == .codeHost ? "Load more organizations and owners…" : "Load more organizations…") {
                loadOrganizations()
            }
        } else if model.organizations.isEmpty {
            Text("This account has no accessible \(model.organizationLabel.lowercased()). Check access in Settings → Integrations.")
                .foregroundStyle(.secondary)
            Button("Refresh access") { loadOrganizations() }
        }
    }

    private func loadOrganizations() {
        Task { await model.loadOrganizations(append: model.nextOrganizationCursor != nil) }
    }

    private var scopePickerContent: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            scopeSearchRow
            if let error = model.scopesError { OwnerIssueBanner(error) { triggerScopeSearch() } }
            scopeList
            if model.nextScopeCursor != nil { Button("Load more…", action: loadMoreScopes).disabled(model.loadingScopes) }
        }
    }

    private var scopeSearchRow: some View {
        HStack(spacing: Spacing.small) {
            TextField(
                scopeNounTitle, text: $model.scopeSearchQuery,
                prompt: Text(model.selectedProvider?.scopePlaceholder ?? "owner/repo")
            )
            .textFieldStyle(.roundedBorder).focused($searchFocused)
            .accessibilityLabel("Search \(scopeNounTitle.lowercased())").onSubmit { triggerScopeSearch() }
            Button("Search") { triggerScopeSearch() }.disabled(model.loadingScopes)
        }
    }

    @ViewBuilder private var scopeList: some View {
        if model.loadingScopes && model.scopes.isEmpty {
            HStack(spacing: Spacing.small) { ProgressView().controlSize(.small); Text("Loading…").checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText) }
        } else if model.scopes.isEmpty && (model.scopesError != nil || model.nextScopeCursor != nil) {
            EmptyView()
        } else if model.scopes.isEmpty {
            Text("No matching \(model.selectedProvider?.scopeNoun.plural ?? "sources").").checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
        } else { scopeResultsList }
    }

    private var scopeResultsList: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: Spacing.compact) {
                ForEach(model.scopes) { scopeOptionRow($0) }
            }
        }
        .frame(height: CGFloat(min(6, model.scopes.count)) * 26)
    }

    private func scopeOptionRow(_ scope: IntegrationScopeEntry) -> some View {
        let selected = model.selectedScope?.canonicalID == scope.canonicalID
        return Button { model.selectScope(scope) } label: {
            HStack(spacing: Spacing.small) {
                Image(systemName: selected ? "checkmark.circle.fill" : "circle")
                    .foregroundStyle(selected ? Color.checklistAccentText : Color.checklistSecondaryText).accessibilityHidden(true)
                Text(scope.displayName).checklistFont(.callout)
                if scope.visibility == .public { Text("Public").checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText) }
                Spacer()
                if let linked = scope.linkedProjectName { Text("Linked to \(linked)").checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText) }
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain).disabled(scope.isAlreadyLinked)
        .accessibilityAddTraits(selected ? .isSelected : [])
        .accessibilityIdentifier("integrations.link.scope." + scope.canonicalID)
    }

    private var epicAndImportSection: some View {
        let noun = model.selectedProvider?.itemNoun ?? DisplayNoun(singular: "issue", plural: "issues")
        return Section("Import") {
            Picker("Epic", selection: epicSelectionBinding) {
                Text("Create when the first \(noun.singular) arrives").tag(Optional<String>.none)
                ForEach(model.availableEpics) { epic in Text(epic.name).tag(Optional(epic.id)) }
            }
            if model.isStartModeLocked {
                LabeledContent("Import", value: model.startMode == .allOpen ? "Started with all open \(noun.plural)." : "Started with only new \(noun.plural).")
            } else {
                Picker("Import", selection: Binding(get: { model.startMode }, set: { model.selectStartMode($0) })) {
                    Text("All open \(noun.plural)").tag(StartMode.allOpen); Text("Only new from now").tag(StartMode.onlyNew)
                }
                .pickerStyle(.radioGroup)
            }
            previewRow(noun: noun)
        }
    }

    @ViewBuilder private func previewRow(noun: DisplayNoun) -> some View {
        switch model.previewState {
        case .idle: EmptyView()
        case .loading:
            HStack(spacing: Spacing.small) { ProgressView().controlSize(.small); Text("Counting open \(noun.plural)…").checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText) }
        case .loaded(let preview):
            Text(IntegrationCopy.previewText(preview, startMode: model.startMode, itemNoun: noun)).checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
        case .failed(let message):
            HStack(spacing: Spacing.small) { Text(message).checklistFont(.caption); Button("Try again") { model.requestPreview() } }
        }
    }

    private var footer: some View {
        VStack(alignment: .trailing, spacing: Spacing.small) {
            if let scope = model.selectedScope, let project = model.selectedProject, !model.isEditing {
                Text("\(scope.canonicalID) → \(project.name)").checklistFont(.bodyStrong).textSelection(.enabled)
            }
            OwnerStepHint(text: model.saveBlockedReason)
            HStack(spacing: Spacing.small) { Spacer(); Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction).disabled(model.saving); saveButton }
        }
    }

    @ViewBuilder private var saveButton: some View {
        let btn = Button("Save link", action: triggerSave).buttonStyle(.borderedProminent).tint(.checklistAccent)
            .disabled(model.saveBlockedReason != nil).accessibilityHint(model.saveBlockedReason ?? "")
            .accessibilityIdentifier("integrations.link.save")
        if model.isEditing && !searchFocused { btn.keyboardShortcut(.defaultAction) } else { btn }
    }

    private var scopeNounTitle: String {
        guard let provider = model.selectedProvider else { return "Source" }
        if provider.category == .errorMonitor { return "\(provider.displayName) \(provider.scopeNoun.singular)" }
        return provider.scopeNoun.singular.capitalized
    }
    private func triggerScopeSearch() { Task { await model.loadScopes() } }
    private func loadMoreScopes() { Task { await model.loadScopes(append: true) } }
    private func triggerSave() { Task { if let saved = await model.save() { onSaved(saved); dismiss() } } }
    private func triggerReceiptCheck() { Task { if await model.checkSaveReceipt() { dismiss() } } }

    private var epicSelectionBinding: Binding<String?> {
        Binding(get: { model.epicMode == .existing ? model.selectedEpicID : nil }, set: { value in
            model.epicMode = value == nil ? .createOnFirstItem : .existing; model.selectedEpicID = value
        })
    }
}
