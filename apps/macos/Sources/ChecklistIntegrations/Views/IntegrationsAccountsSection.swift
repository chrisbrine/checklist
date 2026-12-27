import AppKit
import ChecklistStyle
import SwiftUI

struct AccountRowCallbacks {
    let onAdd: () -> Void
    let onEdit: (IntegrationConnection, SetupMethodKind?) -> Void
    let onDetails: (IntegrationConnection) -> Void
    let onDisconnect: (IntegrationConnection) -> Void
    let onLinkProject: (IntegrationConnection) -> Void
}

/// Accounts section of Settings → Integrations (§2.2, §B #10, §C #14-#15, §D #22).
struct IntegrationsAccountsSection: View {
    let store: IntegrationsStore
    let actions: AccountRowCallbacks

    var body: some View { Section { sectionContent } header: { sectionHeader } }

    @ViewBuilder private var sectionContent: some View {
        if let err = store.sectionErrors[.providers] { OwnerIssueBanner(err) { Task { await store.refresh() } } }
        if let err = store.sectionErrors[.overview] { OwnerIssueBanner(err) { Task { await store.refresh() } } }
        if store.visibleConnections.isEmpty, store.hasSuccessfulOverview {
            Text("No accounts connected.").checklistFont(.callout).foregroundStyle(Color.checklistSecondaryText)
        } else if !store.visibleConnections.isEmpty {
            ForEach(store.visibleConnections) { AccountRowView(account: $0, store: store, actions: actions) }
        }
    }

    private var sectionHeader: some View {
        HStack {
            Text("Accounts"); Spacer()
            Button("Add account…", action: actions.onAdd)
                .disabled(store.enabledProviders.isEmpty || store.isStale)
                .accessibilityIdentifier("integrations.accounts.add")
        }
    }
}

private struct AccountRowView: View {
    let account: IntegrationConnection, store: IntegrationsStore, actions: AccountRowCallbacks

    var body: some View {
        ViewThatFits(in: .horizontal) {
            HStack(alignment: .center, spacing: Spacing.control) { accountInfo; Spacer(minLength: Spacing.small); trailingControls }
            VStack(alignment: .leading, spacing: Spacing.small) { accountInfo; trailingControls }
        }
        .padding(.vertical, Spacing.tight).help(tooltipText).accessibilityIdentifier("integrations.account.\(account.id)")
    }

    private var accountInfo: some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            titleRow
            Text(subtitleText).checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText).fixedSize(horizontal: false, vertical: true)
            if account.state == .active, linkCount == 0 { noLinksRow }
        }
    }

    private var titleRow: some View {
        HStack(spacing: Spacing.compact) {
            Image(systemName: (provider?.category ?? .other).symbolName).checklistFont(.body).foregroundStyle(Color.checklistSecondaryText).accessibilityHidden(true)
            Text(titleText).checklistFont(.bodyStrong)
            if account.state == .needsAttention { StatusPill(name: "Needs attention", category: "blocked") }
            else if account.state == .revoked { StatusPill(name: "Disconnected", category: "draft") }
        }
    }

    private var noLinksRow: some View {
        HStack(spacing: Spacing.small) {
            Text("No projects linked yet.").checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            Button("Link a project…") { actions.onLinkProject(account) }.buttonStyle(.link).disabled(store.isStale)
        }
    }

    private var trailingControls: some View {
        HStack(spacing: Spacing.small) {
            if isValidating { ProgressView().controlSize(.small) }
            if let fixTitle = fixAction.buttonTitle { Button(fixTitle, action: performFixAction).disabled(store.isStale || isValidating) }
            overflowMenu
        }
    }

    private var overflowMenu: some View {
        Menu { menuItems } label: { Image(systemName: "ellipsis.circle") }
            .menuStyle(.borderlessButton).fixedSize().accessibilityLabel("More actions for \(providerName), \(account.accountDisplay)")
    }

    @ViewBuilder private var menuItems: some View {
        if account.state == .revoked {
            Button("Reconnect…") { actions.onEdit(account, account.setupMethod) }.disabled(store.isStale)
            Button("Details") { actions.onDetails(account) }
            Button("Copy details", action: copySupportDetails)
        } else {
            if account.state == .active { Button("Link a project…") { actions.onLinkProject(account) }.disabled(store.isStale) }
            Button("Check access") { Task { await store.validateConnection(account) } }.disabled(store.isStale || isValidating)
            methodEditButton
            Button("Details") { actions.onDetails(account) }
            Button("Copy details", action: copySupportDetails)
            Divider()
            Button("Disconnect…", role: .destructive) { actions.onDisconnect(account) }.disabled(store.isStale)
        }
    }

    @ViewBuilder private var methodEditButton: some View {
        switch account.setupMethod {
        case .vaultReference: Button("Change secret name…") { actions.onEdit(account, .vaultReference) }.disabled(store.isStale)
        case .appFlow:
            Button(account.reasonCode == .installationMissing ? "Continue setup…" : "Reconnect app…") { actions.onEdit(account, .appFlow) }.disabled(store.isStale)
        default:
            Button("Replace \(provider?.tokenMethodLabel.lowercased() ?? "token")…") { actions.onEdit(account, .token) }.disabled(store.isStale)
        }
    }

    private var provider: IntegrationProviderManifest? { store.provider(for: account.providerID) }
    private var providerName: String { provider?.displayName ?? account.providerID }
    private var linkCount: Int { store.linkCount(for: account.id) }
    private var isValidating: Bool { store.validatingConnectionIDs.contains(account.id) }
    private var directSettingsURL: URL? { resolvedAccountSettingsURL() }
    private var fixAction: ReasonFixAction { IntegrationCopy.fixAction(for: account, canOpenDirectSettings: directSettingsURL != nil) }
    private var titleText: String { provider?.host.mode == .configurable && !account.host.isEmpty ? "\(providerName) (\(account.host))" : providerName }

    private var subtitleText: String {
        if account.state == .revoked { return account.accountDisplay }
        if account.state == .needsAttention, let code = account.reasonCode {
            var ctx = ReasonMessageContext(providerName: providerName, scopeNoun: provider?.scopeNoun.singular ?? "repository", timeZone: store.timeZone)
            ctx.missingPermissions = account.missingPermissions; ctx.expiresAt = account.expiresAt
            return IntegrationCopy.reasonMessage(code, context: ctx)
        }
        let base = "Connected as \(account.accountDisplay)"
        guard IntegrationDateFormat.isExpiringSoon(account.expiresAt), let expires = account.expiresAt else { return base }
        return "\(base) · Token expires \(IntegrationDateFormat.shortDayMonth(expires, timeZone: store.timeZone))"
    }

    private var tooltipText: String {
        var parts: [String] = []
        if !account.permissionSummary.isEmpty { parts.append(account.permissionSummary) }
        let method = store.methodDisplayLabel(for: account)
        if !method.isEmpty { parts.append(method) }
        if let checked = account.lastCheckedAt { parts.append("Checked \(IntegrationDateFormat.timestamp(checked, timeZone: store.timeZone))") }
        if let expires = account.expiresAt { parts.append("Expires \(IntegrationDateFormat.shortDayMonth(expires, timeZone: store.timeZone))") }
        return parts.joined(separator: " · ")
    }

    private func performFixAction() {
        switch fixAction {
        case .replaceToken: actions.onEdit(account, .token)
        case .changeSecretName: actions.onEdit(account, .vaultReference)
        case .continueSetup: actions.onEdit(account, .appFlow)
        case .reconnect, .openSetup: actions.onEdit(account, account.setupMethod)
        case .checkAccess: Task { await store.validateConnection(account) }
        case .openSettingsPage:
            if let url = directSettingsURL { NSWorkspace.shared.open(url) } else { actions.onEdit(account, account.setupMethod) }
        default: break
        }
    }

    private func resolvedAccountSettingsURL() -> URL? {
        guard let provider, let kind = account.setupMethod,
              let template = provider.setupMethods.first(where: { $0.kind == kind })?.settingsPage?.urlTemplate else { return nil }
        return HostAllowlistValidator.resolvedSettingsURL(
            template: template, inputs: provider.host.mode == .configurable ? ["host": account.host] : [:],
            manifest: provider, configuredHost: account.host
        )
    }

    private func copySupportDetails() {
        let text = IntegrationCopy.supportDetailsText(providerName: providerName, connection: account, timeZone: store.timeZone)
        NSPasteboard.general.clearContents(); NSPasteboard.general.setString(text, forType: .string)
    }
}

struct AccountDetailsSheet: View {
    let connection: IntegrationConnection, provider: IntegrationProviderManifest?, methodLabel: String, timeZone: TimeZone
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            Text("\(provider?.displayName ?? connection.providerID) · \(connection.accountDisplay)").checklistFont(.sectionTitle)
            Form {
                if !methodLabel.isEmpty { LabeledContent("Method", value: methodLabel) }
                if !connection.host.isEmpty { LabeledContent("Host", value: connection.host) }
                if !connection.permissionSummary.isEmpty { LabeledContent("Permissions", value: connection.permissionSummary) }
                if let checked = connection.lastCheckedAt { LabeledContent("Last check", value: IntegrationDateFormat.timestamp(checked, timeZone: timeZone)) }
                if let expires = connection.expiresAt { LabeledContent("Expires", value: IntegrationDateFormat.timestamp(expires, timeZone: timeZone)) }
            }
            .formStyle(.grouped)
            HStack { Spacer(); Button("Done") { dismiss() }.keyboardShortcut(.defaultAction) }
        }
        .padding(Spacing.section).frame(width: 440, height: 320)
    }
}
