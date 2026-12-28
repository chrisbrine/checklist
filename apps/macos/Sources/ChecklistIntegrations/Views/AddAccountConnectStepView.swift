import AppKit
import ChecklistStyle
import SwiftUI

/// Screen 2 of AddAccountWizardSheet: method picker, inputs, steps, permissions and credentials (§2.3, §C, §F).
struct AddAccountConnectStepView: View {
    @Bindable var model: AddAccountViewModel
    let provider: IntegrationProviderManifest
    let onCancel: () -> Void
    @FocusState private var focusedField: String?

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            header
            if model.showsMethodPicker { methodPicker }
            if model.usesDeviceAuthorization, let service = model.deviceProvider {
                deviceAuthorization(service)
            } else if let method = model.currentMethod { methodBody(method) }
        }
        .onAppear { focusFirstEmptyInput() }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            Task { await model.verifyAppInstallation(explicitCheck: false) }
        }
    }

    private func deviceAuthorization(_ service: DeviceProvider) -> some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            Text(service.permissions).checklistFont(.callout).fixedSize(horizontal: false, vertical: true)
            if model.needsDeviceClientID && model.deviceTask == nil && !model.inputsDisabled {
                clientRegistration(service)
            }
            if let code = model.deviceCode {
                Text("Enter this code on \(provider.displayName) to approve access. Keep it private.")
                Text(verbatim: code).font(.title.monospaced().bold()).privacySensitive()
                    .accessibilityIdentifier("integrations.addAccount.userCode")
                Button("Open browser again") { model.openURL(service.verificationURL) }
            }
            AddAccountOutcomeBanner(model: model, providerName: provider.displayName)
            deviceControls
        }
    }

    private func clientRegistration(_ service: DeviceProvider) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            if service == .github {
                Link("Open your GitHub OAuth apps ↗", destination: URL(string: "https://github.com/settings/developers")!)
                Text("Open the app, check Enable Device Flow and save. Copy its Client ID below.")
                    .fixedSize(horizontal: false, vertical: true)
                Link("Register a new OAuth app ↗", destination: URL(string: "https://github.com/settings/applications/new")!)
                    .checklistFont(.caption)
            } else {
                Link("Open Sentry Applications ↗", destination: DeviceProvider.sentryApplications)
                Text("1. Open an existing Public application, or choose Create New Application.")
                Text("2. For a new app, select **Public** instead of Confidential, then Create Application.")
                Text("3. Copy the Client ID below. After you authorize, enter the code on Sentry.")
            }
            TextField("Public OAuth client ID", text: $model.deviceClientID).textFieldStyle(.roundedBorder)
            Text("Use only the client ID for this sign-in. Never paste a secret or token.").checklistFont(.caption)
            if !model.deviceClientID.isEmpty { OwnerStepHint(text: model.deviceBlockedReason) }
        }
    }

    private var deviceControls: some View {
        HStack {
            if model.deviceTask != nil && !model.inputsDisabled {
                ProgressView().controlSize(.small)
                Text(model.deviceCode == nil ? "Getting a code…" : "Waiting for approval…")
            }
            Spacer()
            Button("Cancel", action: onCancel).keyboardShortcut(.cancelAction)
            if model.deviceTask == nil {
                Button("Authorize with \(provider.displayName)") { model.beginDeviceAuthorization() }
                    .buttonStyle(.borderedProminent).tint(.checklistAccent)
                    .keyboardShortcut(.defaultAction).disabled(model.connectBlockedReason != nil)
                    .accessibilityIdentifier("integrations.addAccount.authorize")
            }
        }
    }

    @ViewBuilder private func methodBody(_ method: SetupMethodSpec) -> some View {
        Text(method.attribution).checklistFont(.callout).foregroundStyle(Color.checklistSecondaryText)
        ScrollView { methodScrollContent(method) }.frame(maxHeight: 380)
        AddAccountOutcomeBanner(model: model, providerName: provider.displayName); footer(method)
    }
    private func methodScrollContent(_ method: SetupMethodSpec) -> some View {
        VStack(alignment: .leading, spacing: Spacing.control) { inputsSection(method); stepsAndPermissionsSection(method); credentialSection(method) }
            .frame(maxWidth: .infinity, alignment: .leading)
    }
    private var header: some View {
        HStack {
            if model.editingConnection == nil && model.providers.count > 1 { Button("Back") { model.goBackToProviders() }.disabled(model.inputsDisabled) }
            Text(model.sheetTitle).checklistFont(.title).accessibilityAddTraits(.isHeader); Spacer()
        }
    }
    private var methodPicker: some View {
        Picker("Setup method", selection: Binding(get: { model.selectedMethodIndex }, set: { model.selectMethod(index: $0) })) {
            if model.deviceProvider != nil { Text("OAuth").tag(AddAccountViewModel.deviceMethodIndex) }
            ForEach(Array(provider.setupMethods.enumerated()), id: \.offset) { idx, method in Text(method.label).tag(idx) }
        }
        .pickerStyle(.segmented).labelsHidden().disabled(model.inputsDisabled).accessibilityIdentifier("integrations.addAccount.methodPicker")
    }
    @ViewBuilder private func inputsSection(_ method: SetupMethodSpec) -> some View {
        let preInputs = method.inputs.filter { $0.id != "vault_secret_name" }
        if !preInputs.isEmpty { VStack(alignment: .leading, spacing: Spacing.small) { ForEach(preInputs) { inputRow($0) } } }
    }
    private func inputRow(_ field: SetupInputField) -> some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            LabeledContent(field.label) {
                TextField(field.placeholder, text: inputBinding(for: field.id))
                    .textFieldStyle(.roundedBorder).disabled(model.inputsDisabled).focused($focusedField, equals: field.id)
            }
            if !field.help.isEmpty { Text(field.help).checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText) }
        }
    }
    @ViewBuilder private func stepsAndPermissionsSection(_ method: SetupMethodSpec) -> some View {
        if !method.steps.isEmpty {
            VStack(alignment: .leading, spacing: Spacing.compact) {
                ForEach(Array(method.steps.prefix(5).enumerated()), id: \.offset) { idx, text in stepRow(index: idx, sentence: text, method: method) }
            }
        }
        if !method.permissions.isEmpty { permissionsCard(method.permissions) }
        if let expiry = method.expiryNote, !expiry.isEmpty { Text(expiry).checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText) }
    }
    private func stepRow(index: Int, sentence: String, method: SetupMethodSpec) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: Spacing.small) {
            Text("\(index + 1). \(sentence)").checklistFont(.callout).fixedSize(horizontal: false, vertical: true)
            if index == 0, method.kind != .appFlow, let page = method.settingsPage, let url = model.resolvedSettingsPageURL {
                Spacer(minLength: Spacing.small)
                Link("\(page.label) ↗", destination: url).checklistFont(.callout).foregroundStyle(Color.checklistAccentText)
            }
        }
    }
    private func permissionsCard(_ permissions: [ProviderPermission]) -> some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            Text("Required permissions").checklistFont(.captionStrong)
            ViewThatFits(in: .horizontal) { permissionsGrid(permissions); permissionsStacked(permissions) }
        }.checklistCard(padding: Spacing.control)
    }
    private func permissionsGrid(_ permissions: [ProviderPermission]) -> some View {
        Grid(alignment: .leadingFirstTextBaseline, horizontalSpacing: Spacing.control, verticalSpacing: Spacing.tight) {
            ForEach(permissions) { perm in
                GridRow {
                    Text(perm.name).checklistFont(.captionEmphasis); Text(perm.level).checklistFont(.caption)
                    Text(perm.reason).checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText).fixedSize(horizontal: false, vertical: true)
                }
            }
        }
    }
    private func permissionsStacked(_ permissions: [ProviderPermission]) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            ForEach(permissions) { perm in
                VStack(alignment: .leading, spacing: Spacing.tight) {
                    Text("\(perm.name) · \(perm.level)").checklistFont(.captionEmphasis)
                    Text(perm.reason).checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText).fixedSize(horizontal: false, vertical: true)
                }
            }
        }
    }
    @ViewBuilder private func credentialSection(_ method: SetupMethodSpec) -> some View {
        switch method.kind {
        case .token: tokenFieldSection
        case .vaultReference: vaultFieldSection
        case .appFlow: AddAccountAppFlowSection(model: model, provider: provider)
        case .unknown: Text("This setup method is not supported in this version.").checklistFont(.callout).foregroundStyle(Color.checklistSecondaryText)
        }
    }
    private var tokenFieldSection: some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            LabeledContent(model.tokenMethodLabel) {
                SecureField("Paste \(model.tokenMethodLabel.lowercased())", text: $model.ephemeralToken)
                    .textFieldStyle(.roundedBorder).disabled(model.inputsDisabled).focused($focusedField, equals: "token")
                    .accessibilityLabel("\(provider.displayName) token, secure field").accessibilityIdentifier("integrations.addAccount.tokenField")
            }
            Text("Sent once and stored encrypted. Checklist never shows it again.").checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
        }
    }
    private var vaultFieldSection: some View {
        let spec = model.vaultFieldSpec
        let label = spec?.label.isEmpty == false ? spec!.label : "Secret name"
        let placeholder = spec?.placeholder.isEmpty == false ? spec!.placeholder : "CHECKLIST_SECRET_NAME"
        let help = spec?.help.isEmpty == false ? spec!.help : "Only the name. Checklist reads the value on the server."
        return VStack(alignment: .leading, spacing: Spacing.tight) {
            LabeledContent(label) {
                TextField(placeholder, text: Binding(get: { model.vaultSecretName }, set: { model.updateVaultSecretName($0) }))
                    .textFieldStyle(.roundedBorder).disabled(model.inputsDisabled).focused($focusedField, equals: "vault_secret_name")
                    .accessibilityIdentifier("integrations.addAccount.vaultField")
            }
            Text(help).checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            if let warning = model.vaultWarning { Text(warning).checklistFont(.caption).foregroundStyle(StatusPillColors.foreground(category: "blocked")) }
        }
    }
    private func footer(_ method: SetupMethodSpec) -> some View {
        let showsPrimary = showsPrimaryAction(method)
        return VStack(alignment: .trailing, spacing: Spacing.small) {
            if showsPrimary { OwnerStepHint(text: model.connectBlockedReason) }
            HStack(spacing: Spacing.small) {
                Spacer(); Button(model.isAppCreatedWaitingInstall ? "Finish later" : "Cancel", action: onCancel).keyboardShortcut(.cancelAction)
                if showsPrimary { primaryFooterButton(method) }
            }
        }
    }
    private func showsPrimaryAction(_ method: SetupMethodSpec) -> Bool {
        guard method.kind == .appFlow else { return true }
        if case .ready = model.appFlowPhase { return true }; if case .failed = model.appFlowPhase { return true }; return false
    }

    private func primaryFooterButton(_ method: SetupMethodSpec) -> some View {
        let title = method.kind == .appFlow ? "Continue in browser" : "Connect"
        let action: () -> Void = method.kind == .appFlow ? { Task { await model.startAppFlow() } } : { Task { await model.submitCredential() } }
        return Button(title, action: action)
            .buttonStyle(.borderedProminent).tint(.checklistAccent)
            .disabled(model.connectBlockedReason != nil).accessibilityHint(model.connectBlockedReason ?? "")
            .keyboardShortcut(.defaultAction).accessibilityIdentifier("integrations.addAccount.primaryAction")
    }

    private func inputBinding(for id: String) -> Binding<String> {
        Binding(get: { model.inputValues[id] ?? "" }, set: { model.inputValues[id] = $0 })
    }

    private func focusFirstEmptyInput() {
        guard let method = model.currentMethod else { return }
        if let first = method.inputs.first(where: { $0.id != "vault_secret_name" && (model.inputValues[$0.id] ?? "").isEmpty }) {
            focusedField = first.id
        } else if method.kind == .token { focusedField = "token" }
        else if method.kind == .vaultReference { focusedField = "vault_secret_name" }
    }
}

private struct AddAccountAppFlowSection: View {
    let model: AddAccountViewModel, provider: IntegrationProviderManifest
    var body: some View {
        switch model.appFlowPhase {
        case .ready: Text("Checklist creates its own \(provider.displayName) app. You choose the \(provider.scopeNoun.plural).").checklistFont(.callout).foregroundStyle(Color.checklistSecondaryText)
        case .waiting: waitingView
        case .creating: HStack(spacing: Spacing.small) { ProgressView().controlSize(.small); Text("Saving the app…").checklistFont(.callout) }
        case .install(_, let installURL): installView(installURL)
        case .failed(let message): OwnerIssueBanner(message)
        }
    }
    private var waitingView: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            HStack(spacing: Spacing.small) { ProgressView().controlSize(.small); Text("Waiting for \(provider.displayName)… Finish in your browser.").checklistFont(.callout) }
            Button("Open browser again") { model.reopenBrowserForAppFlow() }
        }
    }
    private func installView(_ installURL: URL) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Text("App created. Now choose its \(provider.scopeNoun.plural).").checklistFont(.bodyStrong)
            if let status = model.appFlowInstallStatus { Text(status).checklistFont(.caption).foregroundStyle(StatusPillColors.foreground(category: "blocked")) }
            installButtons(installURL)
        }
    }
    private func installButtons(_ installURL: URL) -> some View {
        HStack(spacing: Spacing.small) {
            Link("Install on \(provider.displayName) ↗", destination: installURL).buttonStyle(.borderedProminent).tint(.checklistAccent)
            Button("I installed it") { Task { await model.verifyAppInstallation(explicitCheck: true) } }.disabled(model.checkingInstallation)
        }
    }
}

private struct AddAccountOutcomeBanner: View {
    let model: AddAccountViewModel, providerName: String
    var body: some View {
        switch model.outcome {
        case .idle, .connected, .recoveredSuccess: EmptyView()
        case .checking: HStack(spacing: Spacing.small) { ProgressView().controlSize(.small); Text("Checking access…").checklistFont(.callout) }
        case .missingPermissions(let missing, let url): missingView(missing: missing, url: url)
        case .lostReply(_, let message, _): lostReplyView(message: message)
        case .failed(let message): OwnerIssueBanner(message)
        }
    }
    private func missingView(missing: [String], url: URL?) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            OwnerIssueBanner("Missing permission: \(missing.joined(separator: ", ")). Turn these on, then connect again.")
            if let url { Link("Open \(providerName) settings page ↗", destination: url).checklistFont(.callout).foregroundStyle(Color.checklistAccentText) }
        }
    }
    private func lostReplyView(message: String) -> some View {
        HStack(spacing: Spacing.small) {
            Text(message).checklistFont(.callout); Spacer()
            Button("Check receipt") { Task { await model.checkLostReplyReceipt() } }
        }
        .checklistCard(padding: Spacing.control)
    }
}
