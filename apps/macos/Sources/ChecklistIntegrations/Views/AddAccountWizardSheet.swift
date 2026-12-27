import ChecklistStyle
import SwiftUI

/// Two-screen Add/Reconnect Account sheet (width 580, §2.3, §C #17-#18).
public struct AddAccountWizardSheet: View {
    @Bindable var model: AddAccountViewModel
    let onFinished: (Bool) -> Void
    @Environment(\.dismiss) private var dismiss
    @FocusState private var focusedProviderID: String?

    public init(model: AddAccountViewModel, onFinished: @escaping (Bool) -> Void) {
        self.model = model; self.onFinished = onFinished
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) { sheetContent }
            .padding(Spacing.section).frame(width: 580).accessibilityIdentifier("integrations.addAccountSheet")
            .onDisappear { model.handleDismissOrLock() }
            .onReceive(DistributedNotificationCenter.default().publisher(for: .init("com.apple.screenIsLocked"))) { _ in
                model.handleDismissOrLock()
            }
    }

    @ViewBuilder private var sheetContent: some View {
        switch model.outcome {
        case .connected(let account, let count):
            connectedView(summary: connectedSummary(account: account, scopeCount: count), canLink: true)
        case .recoveredSuccess(let message):
            connectedView(summary: message, canLink: false)
        default:
            if model.step == .chooseProvider { chooseProviderView }
            else if let provider = model.selectedProvider {
                AddAccountConnectStepView(model: model, provider: provider, onCancel: handleCancel)
            }
        }
    }

    private var chooseProviderView: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            Text("Add account").checklistFont(.title).accessibilityAddTraits(.isHeader)
            Text("Choose a service to connect.").checklistFont(.callout).foregroundStyle(Color.checklistSecondaryText)
            VStack(spacing: Spacing.small) { ForEach(model.providers) { providerButton($0) } }
            HStack { Spacer(); Button("Cancel", action: handleCancel).keyboardShortcut(.cancelAction) }
        }
        .onAppear { focusedProviderID = model.providers.first?.id }
    }

    private func providerButton(_ provider: IntegrationProviderManifest) -> some View {
        Button { model.selectProvider(provider) } label: {
            HStack(spacing: Spacing.control) {
                Image(systemName: provider.category.symbolName)
                    .checklistFont(.sectionTitle).foregroundStyle(Color.checklistAccentText).frame(width: 24).accessibilityHidden(true)
                VStack(alignment: .leading, spacing: Spacing.tight) {
                    Text(provider.displayName).checklistFont(.bodyStrong)
                    Text(provider.summary).checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
                }
                Spacer()
                Image(systemName: "chevron.right").checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText).accessibilityHidden(true)
            }
            .padding(Spacing.control).checklistCard(padding: Spacing.none).contentShape(Rectangle())
        }
        .buttonStyle(.plain).focused($focusedProviderID, equals: provider.id).accessibilityIdentifier("integrations.provider.\(provider.id)")
    }

    private func connectedView(summary: String, canLink: Bool) -> some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            Label("Connected", systemImage: "checkmark.circle.fill")
                .checklistFont(.title).foregroundStyle(StatusPillColors.foreground(category: "done"))
            Text(summary).checklistFont(.body).fixedSize(horizontal: false, vertical: true)
            connectedActions(canLink: canLink)
        }
    }

    private func connectedActions(canLink: Bool) -> some View {
        HStack {
            Spacer()
            if canLink {
                Button("Done") { finish(openLink: false) }.accessibilityIdentifier("integrations.addAccount.done")
                Button("Link a project…") { finish(openLink: true) }
                    .buttonStyle(.borderedProminent).tint(.checklistAccent).keyboardShortcut(.defaultAction)
                    .accessibilityIdentifier("integrations.addAccount.linkProject")
            } else {
                Button("Done") { finish(openLink: false) }
                    .buttonStyle(.borderedProminent).tint(.checklistAccent).keyboardShortcut(.defaultAction)
                    .accessibilityIdentifier("integrations.addAccount.done")
            }
        }
    }

    private func connectedSummary(account: IntegrationConnection, scopeCount: Int?) -> String {
        let base = "Connected as \(account.accountDisplay)."
        if !account.permissionSummary.isEmpty { return "\(base) \(account.permissionSummary)" }
        if !account.grantedScopes.isEmpty { return "\(base) Access: \(account.grantedScopes.joined(separator: ", "))." }
        guard let scopeCount, let noun = model.selectedProvider?.scopeNoun else { return base }
        return "\(base) It can read \(scopeCount) \(noun.form(for: scopeCount))."
    }

    private func handleCancel() {
        if model.isWaitingForAppFlow { model.cancelAppFlow(); return }
        model.handleDismissOrLock(); dismiss()
    }

    private func finish(openLink: Bool) { model.handleDismissOrLock(); onFinished(openLink); dismiss() }
}
