import AppKit
import ChecklistStyle
import SwiftUI

/// Top-level Settings → Integrations view fitting the 740×640 Settings window (§2).
public struct IntegrationsSettingsView: View {
    @Bindable var store: IntegrationsStore
    private let refreshID: UUID?
    @State private var addAccountModel: AddAccountViewModel?; @State private var linkSheetModel: LinkProjectViewModel?
    @State private var detailsAccount: IntegrationConnection?; @State private var pendingDisconnect: IntegrationConnection?
    @State private var pendingRemoveLink: IntegrationLink?

    public init(store: IntegrationsStore, refreshID: UUID? = nil) { self.store = store; self.refreshID = refreshID }

    public var body: some View {
        rootContent
            .accessibilityIdentifier("integrations.settings")
            .task(id: refreshID) { await store.refresh() }
            .sheet(item: addAccountBinding) { box in
                AddAccountWizardSheet(model: box.model, onFinished: { handleAccountFinished(shouldOpenLink: $0) })
            }
            .sheet(item: linkSheetBinding) { box in
                LinkProjectSheet(model: box.model, onSaved: { saved in
                    if let started = box.model.startedCheckRun {
                        store.recordStartedProjectCheck(projectID: started.projectID, runID: started.runID)
                    }
                    Task { await store.refresh(eventProjectID: saved.projectID) }
                })
            }
            .sheet(item: $detailsAccount) { acct in
                AccountDetailsSheet(connection: acct, provider: store.provider(for: acct.providerID), methodLabel: store.methodDisplayLabel(for: acct), timeZone: store.timeZone)
            }
            .confirmationDialog(disconnectTitle, isPresented: disconnectPresented, titleVisibility: .visible) {
                Button("Cancel", role: .cancel) { pendingDisconnect = nil }
                Button("Disconnect", role: .destructive) { confirmDisconnect() }
            } message: {
                if let acct = pendingDisconnect {
                    Text(IntegrationCopy.disconnectMessage(linkCount: store.linkCount(for: acct.id), pendingActionCount: acct.pendingActionCount))
                }
            }
            .confirmationDialog(removeLinkTitle, isPresented: removeLinkPresented, titleVisibility: .visible) {
                Button("Cancel", role: .cancel) { pendingRemoveLink = nil }
                Button("Remove link", role: .destructive) { confirmRemoveLink() }
            } message: {
                if let link = pendingRemoveLink {
                    Text(IntegrationCopy.removeLinkMessage(itemPlural: store.provider(for: link.providerID)?.itemNoun.plural ?? "issues"))
                }
            }
    }

    @ViewBuilder private var rootContent: some View {
        if store.accessRefused {
            ContentUnavailableView("Access refused", systemImage: "lock.slash", description: Text("Reconnect this Mac to Checklist in Connection."))
        } else if store.featureUnavailable {
            ContentUnavailableView("Integrations unavailable", systemImage: "puzzlepiece.extension", description: Text("This server does not support integrations yet."))
        } else if store.loading && !store.hasLoaded { loadingView }
        else if store.isOfflineFirstLoad { offlineFirstLoadView }
        else if store.isEmptyState { emptyStateView }
        else { contentForm }
    }

    private var loadingView: some View {
        VStack(spacing: Spacing.small) {
            ProgressView().controlSize(.small)
            Text("Loading integrations…").checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private var offlineFirstLoadView: some View {
        VStack(spacing: Spacing.control) {
            Spacer()
            OwnerIssueBanner("Checklist can’t reach the server. Try again when it reconnects.") { Task { await store.refresh() } }
                .frame(maxWidth: 420)
            Spacer()
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity).padding(Spacing.page)
    }

    private var contentForm: some View {
        Form {
            noticesSection
            IntegrationsChecksSection(store: store)
            IntegrationsAccountsSection(store: store, actions: AccountRowCallbacks(
                onAdd: { openAddAccount() }, onEdit: { openAddAccount(editing: $0, preferredMethod: $1) },
                onDetails: { detailsAccount = $0 }, onDisconnect: { pendingDisconnect = $0 },
                onLinkProject: { openLinkSheet(connectionID: $0.id) }
            ))
            IntegrationsLinkedProjectsSection(
                store: store, onAddLink: { openLinkSheet(projectID: $0) },
                onEditLink: { openLinkSheet(editing: $0) }, onRemoveLink: { pendingRemoveLink = $0 }
            )
        }
        .formStyle(.grouped)
    }

    @ViewBuilder private var noticesSection: some View {
        if store.hasPausedLinks { Section { postRestoreBanner } }
        if store.isStale { Section { staleBanner } }
        if let message = store.uncertainMessage { Section { uncertainBanner(message) } }
        if let error = store.actionError { Section { OwnerIssueBanner(error) } }
    }

    private var staleBanner: some View {
        OwnerIssueBanner("Information may be out of date") { Task { await store.refresh() } }
    }

    private func uncertainBanner(_ message: String) -> some View {
        HStack(spacing: Spacing.control) {
            Text(message).checklistFont(.callout); Spacer()
            Button("Check receipt") { Task { await store.checkUncertainReceipt() } }
        }
    }

    private var postRestoreBanner: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Label("Links are paused", systemImage: "exclamationmark.triangle")
                .checklistFont(.bodyStrong).foregroundStyle(StatusPillColors.foreground(category: "blocked"))
            Text("This server was restored from a backup. Resume when you are sure no other copy is running.")
                .checklistFont(.callout).foregroundStyle(Color.checklistSecondaryText).fixedSize(horizontal: false, vertical: true)
            Button("Resume all links") { Task { await store.resumeAllPausedLinks() } }
                .buttonStyle(.borderedProminent).tint(.checklistAccent).disabled(store.resumingLinks || store.isStale)
                .accessibilityIdentifier("integrations.resumeAllLinks")
        }
        .padding(.vertical, Spacing.tight).accessibilityElement(children: .contain)
    }

    private var emptyStateView: some View {
        VStack(spacing: Spacing.control) {
            Spacer()
            Image(systemName: "puzzlepiece.extension").font(.system(size: 32)).foregroundStyle(Color.checklistSecondaryText).accessibilityHidden(true)
            Text("No accounts connected").checklistFont(.sectionTitle)
            Text(IntegrationCopy.emptyStateDescription(providers: store.providers)).checklistFont(.callout)
                .foregroundStyle(Color.checklistSecondaryText).multilineTextAlignment(.center).frame(maxWidth: 420)
            Button("Add account…") { openAddAccount() }.buttonStyle(.borderedProminent).tint(.checklistAccent)
                .disabled(store.enabledProviders.isEmpty || store.isStale).accessibilityIdentifier("integrations.empty.addAccount")
            Text("An AI agent can also set this up for you.").checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            Spacer()
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity).padding(Spacing.page)
    }

    private func openAddAccount(editing: IntegrationConnection? = nil, preferredMethod: SetupMethodKind? = nil) {
        addAccountModel = store.makeAddAccountViewModel(editing: editing, preferredMethod: preferredMethod, openURL: { NSWorkspace.shared.open($0) })
    }
    private func openLinkSheet(projectID: String? = nil, connectionID: String? = nil, editing: IntegrationLink? = nil) {
        linkSheetModel = store.makeLinkProjectViewModel(preselectedProjectID: projectID, preselectedConnectionID: connectionID, editing: editing)
    }
    private func handleAccountFinished(shouldOpenLink: Bool) {
        let createdID = addAccountModel?.connectedAccountID; addAccountModel = nil
        Task { await store.refresh(); if shouldOpenLink { openLinkSheet(connectionID: createdID) } }
    }

    private var addAccountBinding: Binding<SheetBox<AddAccountViewModel>?> { Binding(get: { addAccountModel.map(SheetBox.init) }, set: { if $0 == nil { addAccountModel = nil } }) }
    private var linkSheetBinding: Binding<SheetBox<LinkProjectViewModel>?> { Binding(get: { linkSheetModel.map(SheetBox.init) }, set: { if $0 == nil { linkSheetModel = nil } }) }
    private var disconnectPresented: Binding<Bool> { Binding(get: { pendingDisconnect != nil }, set: { if !$0 { pendingDisconnect = nil } }) }
    private var removeLinkPresented: Binding<Bool> { Binding(get: { pendingRemoveLink != nil }, set: { if !$0 { pendingRemoveLink = nil } }) }
    private var disconnectTitle: String {
        guard let acct = pendingDisconnect else { return "Disconnect account?" }
        return "Disconnect \(store.provider(for: acct.providerID)?.displayName ?? "Account") (\(acct.accountDisplay))?"
    }
    private var removeLinkTitle: String { pendingRemoveLink.map { "Remove the link to \($0.scopeDisplay)?" } ?? "Remove link?" }
    private func confirmDisconnect() { guard let acct = pendingDisconnect else { return }; pendingDisconnect = nil; Task { await store.disconnectConnection(acct) } }
    private func confirmRemoveLink() { guard let link = pendingRemoveLink else { return }; pendingRemoveLink = nil; Task { await store.removeLink(link) } }
}

private struct SheetBox<Model: AnyObject>: Identifiable { var id: ObjectIdentifier { ObjectIdentifier(model) }; let model: Model }
private extension AddAccountViewModel {
    var connectedAccountID: String? { if case .connected(let c, _) = outcome { return c.id }; return nil }
}
