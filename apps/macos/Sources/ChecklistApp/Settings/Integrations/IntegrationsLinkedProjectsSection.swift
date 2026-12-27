import AppKit
import ChecklistIntegrations
import ChecklistStyle
import SwiftUI

/// Linked project sections of Settings → Integrations (§2.4).
/// Switches to a project picker automatically when more than six projects have links.
struct IntegrationsLinkedProjectsSection: View {
    @Bindable var store: IntegrationsStore
    var project: IntegrationProjectSummary?
    @State private var editor: LinkProjectViewModel?
    @State private var removal: IntegrationLink?

    var body: some View {
        sections
            .sheet(item: $editor, content: editSheet)
            .onChange(of: store.activeConnections) { _, accounts in
                guard let editor, !editor.isEditing, !editor.saving, editor.uncertainSaveCommandID == nil,
                      let selected = editor.selectedConnection else { return }
                let current = accounts.first { $0.id == selected.id }
                if current?.revision != selected.revision { self.editor = nil }
            }
            .confirmationDialog(removeTitle, isPresented: removalPresented, titleVisibility: .visible) {
                Button("Cancel", role: .cancel) { removal = nil }
                if let link = removal {
                    Button("Remove link", role: .destructive) { remove(link) }
                }
            } message: {
                if let link = removal {
                    Text(IntegrationCopy.removeLinkMessage(itemPlural: store.provider(for: link.providerID)?.itemNoun.plural ?? "issues"))
                }
            }
    }

    private func remove(_ link: IntegrationLink) { Task { await store.removeLink(link) } }

    private func editSheet(_ model: LinkProjectViewModel) -> some View {
        LinkProjectSheet(model: model) { saved in
            if let started = model.startedCheckRun {
                store.recordStartedProjectCheck(projectID: started.projectID, runID: started.runID)
            }
            Task { await store.refresh(eventProjectID: saved.projectID) }
        }
    }

    @ViewBuilder private var sections: some View {
        if let project {
            VStack(alignment: .leading, spacing: Spacing.control) {
                if let group = store.linkedProjectGroups.first(where: { $0.id == project.id }) {
                    projectHeader(group)
                    projectRows(group)
                } else {
                    Text("No sources linked to this project.").foregroundStyle(.secondary)
                }
                addLink(project)
            }
        } else {
            if store.usesProjectPicker { projectPickerSection }
            ForEach(store.displayedProjectGroups) { group in projectSection(group) }
        }
    }

    @ViewBuilder private func addLink(_ project: IntegrationProjectSummary) -> some View {
        if project.archived {
            Text("Unarchive this project to add a link.")
        } else if store.activeConnections.isEmpty {
            Text("Connect an account in Settings → Integrations, then return here.")
        } else {
            Button("Add link…") { editor = store.makeLinkProjectViewModel(preselectedProjectID: project.id) }
                .buttonStyle(.borderedProminent)
                .disabled(store.isStale || !store.hasSuccessfulOverview || store.loading)
                .accessibilityIdentifier("integrations.project.addLink.\(project.id)")
        }
    }

    private var removeTitle: String { removal.map { "Remove the link to \($0.scopeDisplay)?" } ?? "Remove link?" }
    private var removalPresented: Binding<Bool> {
        Binding(get: { removal != nil }, set: { if !$0 { removal = nil } })
    }

    private var projectPickerSection: some View {
        Section("Linked projects") {
            Picker("Project", selection: $store.selectedProjectFilterID) {
                ForEach(store.linkedProjectGroups) { group in Text(group.project.name).tag(Optional(group.id)) }
            }
        }
    }

    private func projectSection(_ group: LinkedProjectGroup) -> some View {
        Section { projectRows(group) } header: { projectHeader(group) }
    }

    private func projectRows(_ group: LinkedProjectGroup) -> some View {
        ForEach(group.links) { link in
            LinkedScopeRowView(
                link: link, store: store, onEdit: { editor = store.makeLinkProjectViewModel(editing: link) },
                onRemove: { removal = link }, onCheckProject: { startCheck(group.project.id) }
            )
        }
    }

    private func projectHeader(_ group: LinkedProjectGroup) -> some View {
        let covered = store.isProjectCoveredByActiveCheck(group.project.id)
        let disabled = covered || store.startingCheckScope == group.project.id || store.isStale
            || group.links.allSatisfy { $0.state != .active }
        return HStack(spacing: Spacing.small) {
            Text(group.project.name); Spacer()
            Button(covered ? "Being checked" : "Check now") { startCheck(group.project.id) }
                .disabled(disabled).accessibilityIdentifier("integrations.project.check.\(group.project.id)")
        }
    }

    private func startCheck(_ projectID: String) {
        Task { await store.startProjectCheck(projectID: projectID) }
    }
}

private struct LinkedScopeRowView: View {
    let link: IntegrationLink, store: IntegrationsStore
    let onEdit: () -> Void, onRemove: () -> Void, onCheckProject: () -> Void

    var body: some View {
        ViewThatFits(in: .horizontal) {
            HStack(alignment: .center, spacing: Spacing.control) { rowText; Spacer(minLength: Spacing.small); trailingControls }
            VStack(alignment: .leading, spacing: Spacing.small) { rowText; trailingControls }
        }
        .padding(.vertical, Spacing.tight).help(skippedTooltip)
        .accessibilityElement(children: .contain).accessibilityLabel(voiceOverSummary)
        .accessibilityIdentifier("integrations.link.\(link.id)")
    }

    private var rowText: some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            HStack(spacing: Spacing.compact) {
                Text(link.scopeDisplay).checklistFont(.bodyStrong)
                if link.visibility == .public { Text("Public").checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText) }
            }
            Text(settingsSummary).checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            HStack(spacing: Spacing.tight) {
                if isLinkFailure {
                    Image(systemName: "exclamationmark.triangle").checklistFont(.caption)
                        .foregroundStyle(StatusPillColors.foreground(category: "blocked")).accessibilityHidden(true)
                }
                Text(resultText).checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
    }

    private var trailingControls: some View {
        HStack(spacing: Spacing.small) {
            if let fixTitle = fixAction.buttonTitle { Button(fixTitle, action: performFixAction).disabled(store.isStale) }
            overflowMenu
        }
    }

    private var overflowMenu: some View {
        Menu {
            Button("Edit…", action: onEdit).disabled(store.isStale)
            if let url = validatedScopeURL { Button("Open in \(providerName) ↗") { NSWorkspace.shared.open(url) } }
            Divider()
            Button("Remove link…", role: .destructive, action: onRemove).disabled(store.isStale)
        } label: { Image(systemName: "ellipsis.circle") }
        .menuStyle(.borderlessButton).fixedSize().accessibilityLabel("More actions for \(link.scopeDisplay)")
    }

    private var provider: IntegrationProviderManifest? { store.provider(for: link.providerID) }
    private var accountFailed: Bool { store.isAccountFailed(connectionID: link.connectionID) }
    private var providerName: String { provider?.displayName ?? link.providerID }
    private var resolvedEpicName: String? { store.epicDisplayName(for: link) }
    private var fixAction: ReasonFixAction { IntegrationCopy.fixAction(for: link, accountFailed: accountFailed) }
    private var isLinkFailure: Bool {
        !accountFailed && link.state == .active && (link.healthState == .needsAttention || (link.lastResult?.failedCount ?? 0) > 0)
    }

    private var resultText: String {
        let ctx = ReasonMessageContext(providerName: providerName, scopeNoun: provider?.scopeNoun.singular ?? "repository", timeZone: store.timeZone)
        return IntegrationCopy.linkLastResultText(link, accountFailed: accountFailed, context: ctx)
    }

    private var doneActionLabel: String {
        provider?.capabilities.resolve == true ? "Resolves on Done" : "Closes on Done"
    }

    private var settingsSummary: String {
        var parts = [resolvedEpicName.map { "Epic “\($0)”" } ?? "Epic created on first item"]
        if link.writeBack.closeOnDone { parts.append(doneActionLabel) }
        if !link.activityNotesEnabled { parts.append("No activity notes") }
        return parts.joined(separator: " · ")
    }

    private var skippedTooltip: String {
        guard let skipped = link.lastResult?.skippedCount, skipped > 0 else { return "" }
        return "\(skipped) already have a ticket"
    }

    private var voiceOverSummary: String {
        let epic = resolvedEpicName.map { "linked to Epic \($0)" } ?? "Epic created on first item"
        let done = link.writeBack.closeOnDone ? doneActionLabel.lowercased() : "does not update on Done"
        return "\(link.scopeDisplay), \(epic), \(done), \(resultText)"
    }

    private var validatedScopeURL: URL? {
        guard let raw = link.scopeURL, let provider else { return nil }
        return HostAllowlistValidator.validatedHTTPSURL(raw, allowlistTemplates: provider.hostAllowlistTemplates, configuredHost: link.host)
    }

    private func performFixAction() {
        switch fixAction {
        case .editLink: onEdit()
        case .removeLink: onRemove()
        case .checkNow: onCheckProject()
        default: break
        }
    }
}
