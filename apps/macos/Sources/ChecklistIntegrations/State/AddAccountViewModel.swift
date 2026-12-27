import Foundation
import Observation

public enum AddAccountStep: Equatable, Sendable { case chooseProvider, connect }

public enum AppFlowPhase: Equatable, Sendable {
    case ready
    case waiting(launchURL: URL)
    case creating
    case install(connection: IntegrationConnection, installURL: URL)
    case failed(String)
}

public enum AccountValidationOutcome: Equatable, Sendable {
    case idle, checking
    case connected(connection: IntegrationConnection, scopeCount: Int?)
    case recoveredSuccess(String)
    case missingPermissions(missing: [String], settingsURL: URL?)
    case lostReply(commandID: String, message: String, methodKind: SetupMethodKind)
    case failed(String)
}

public protocol OAuthLoopbackControlling: AnyObject, Sendable {
    var state: String { get }
    func start(manifestActionURL: URL?, manifestJSON: String?) async throws -> LoopbackOAuthSessionInfo
    func updateManifestPage(actionURL: URL, manifestJSON: String) throws
    func waitForCallback() async throws -> LoopbackOAuthCallback
    func cancel()
}

extension LoopbackOAuthReceiver: OAuthLoopbackControlling {}

public struct AddAccountConfig: Sendable {
    public var editing: IntegrationConnection?
    public var preferredMethod: SetupMethodKind?
    public var openURL: @MainActor (URL) -> Void
    public var receiverFactory: @Sendable () -> any OAuthLoopbackControlling
    public var announce: @MainActor (String) -> Void

    public init(
        editing: IntegrationConnection? = nil,
        preferredMethod: SetupMethodKind? = nil,
        openURL: @escaping @MainActor (URL) -> Void = { _ in },
        receiverFactory: @escaping @Sendable () -> any OAuthLoopbackControlling = { LoopbackOAuthReceiver() },
        announce: @escaping @MainActor (String) -> Void = { IntegrationVoiceOver.announce($0) }
    ) {
        self.editing = editing; self.preferredMethod = preferredMethod
        self.openURL = openURL; self.receiverFactory = receiverFactory; self.announce = announce
    }
}

/// `@MainActor` wizard state machine for Add / Reconnect / Replace Token / Continue Setup (§2.3).
/// Pasted tokens live ONLY in ephemeral local state and are cleared before network I/O.
@MainActor
@Observable
public final class AddAccountViewModel {
    public let providers: [IntegrationProviderManifest]
    public let editingConnection: IntegrationConnection?

    public internal(set) var step: AddAccountStep = .chooseProvider
    public internal(set) var selectedProvider: IntegrationProviderManifest?
    public internal(set) var selectedMethodIndex = 0

    public var inputValues: [String: String] = [:]
    public var ephemeralToken = ""
    public var vaultSecretName = ""
    public var vaultWarning: String?

    public internal(set) var appFlowPhase: AppFlowPhase = .ready
    public internal(set) var appFlowInstallStatus: String?
    public internal(set) var outcome: AccountValidationOutcome = .idle
    public internal(set) var checkingInstallation = false

    let client: any IntegrationsClientProtocol
    let openURL: @MainActor (URL) -> Void
    let receiverFactory: @Sendable () -> any OAuthLoopbackControlling
    let announce: @MainActor (String) -> Void
    var activeReceiver: (any OAuthLoopbackControlling)?
    var appFlowTask: Task<Void, Never>?

    public init(
        client: any IntegrationsClientProtocol,
        providers: [IntegrationProviderManifest],
        config: AddAccountConfig = .init()
    ) {
        self.client = client; self.providers = providers; self.editingConnection = config.editing
        self.openURL = config.openURL; self.receiverFactory = config.receiverFactory; self.announce = config.announce
        configureInitialState(editing: config.editing, preferredMethod: config.preferredMethod)
    }

    public var currentMethod: SetupMethodSpec? {
        guard let provider = selectedProvider, !provider.setupMethods.isEmpty else { return nil }
        return provider.setupMethods[min(max(0, selectedMethodIndex), provider.setupMethods.count - 1)]
    }

    public var showsMethodPicker: Bool { (selectedProvider?.setupMethods.count ?? 0) > 1 }
    public var tokenMethodLabel: String { selectedProvider?.tokenMethodLabel ?? "Token" }

    public var vaultFieldSpec: SetupInputField? {
        currentMethod?.inputs.first { $0.id == "vault_secret_name" }
    }

    public var sheetTitle: String {
        let name = selectedProvider?.displayName ?? "account"
        guard let editing = editingConnection else { return "Connect \(name)" }
        if editing.state == .revoked { return "Reconnect \(name)" }
        if editing.reasonCode == .installationMissing { return "Continue \(name) setup" }
        if currentMethod?.kind == .vaultReference { return "Change secret name" }
        return "Replace \(tokenMethodLabel.lowercased())"
    }

    public var isWaitingForAppFlow: Bool {
        if case .waiting = appFlowPhase { return true }; return false
    }

    public var isAppCreatedWaitingInstall: Bool {
        if case .install = appFlowPhase { return true }; return false
    }

    public var resolvedSettingsPageURL: URL? {
        guard let provider = selectedProvider, let template = currentMethod?.settingsPage?.urlTemplate else { return nil }
        return HostAllowlistValidator.resolvedSettingsURL(
            template: template, inputs: inputValues, manifest: provider, configuredHost: effectiveHost
        )
    }

    public var effectiveHost: String? {
        guard let provider = selectedProvider else { return nil }
        guard provider.host.mode == .configurable else { return provider.host.defaultHost }
        return HostAllowlistValidator.normalizeHost(inputValues["host"] ?? editingConnection?.host)
    }

    public var inputsDisabled: Bool {
        if case .checking = outcome { return true }
        if case .creating = appFlowPhase { return true }
        return false
    }

    public var connectBlockedReason: String? {
        guard let method = currentMethod, selectedProvider != nil else { return "Choose a provider first." }
        if inputsDisabled { return "Checking access…" }
        if let inputReason = missingInputReason(method: method) { return inputReason }
        return credentialBlockedReason(kind: method.kind)
    }

    public func selectProvider(_ provider: IntegrationProviderManifest) {
        clearEphemeralToken(); cancelAppFlow()
        selectedProvider = provider; selectedMethodIndex = 0
        inputValues = [:]; vaultSecretName = ""; vaultWarning = nil
        appFlowInstallStatus = nil; outcome = .idle; step = .connect
    }

    public func selectMethod(index: Int) {
        guard index != selectedMethodIndex else { return }
        clearEphemeralToken(); cancelAppFlow()
        selectedMethodIndex = index; vaultWarning = nil; appFlowInstallStatus = nil; outcome = .idle
    }

    public func goBackToProviders() {
        clearEphemeralToken(); cancelAppFlow()
        step = .chooseProvider; appFlowInstallStatus = nil; outcome = .idle
    }

    public func clearEphemeralToken() { ephemeralToken = "" }
    public func handleDismissOrLock() { clearEphemeralToken(); cancelAppFlow() }

    public func updateVaultSecretName(_ newValue: String) {
        if SecretShapeDetector.looksLikeSecret(newValue) {
            vaultSecretName = ""
            let msg = IntegrationCopy.tokenInVaultWarning(tokenMethodLabel: tokenMethodLabel)
            vaultWarning = msg; announce(msg); return
        }
        vaultSecretName = newValue
        if !newValue.isEmpty { vaultWarning = nil }
    }

    private func configureInitialState(editing: IntegrationConnection?, preferredMethod: SetupMethodKind?) {
        if let editing, let match = providers.first(where: { $0.id == editing.providerID }) {
            configureEditing(editing, provider: match, preferredMethod: preferredMethod)
        } else if providers.count == 1, let only = providers.first {
            selectedProvider = only; step = .connect
        }
    }

    private func configureEditing(
        _ editing: IntegrationConnection,
        provider: IntegrationProviderManifest,
        preferredMethod: SetupMethodKind?
    ) {
        selectedProvider = provider; step = .connect
        let desired = preferredMethod ?? editing.setupMethod
        if let desired, let idx = provider.setupMethods.firstIndex(where: { $0.kind == desired }) { selectedMethodIndex = idx }
        if provider.host.mode == .configurable, !editing.host.isEmpty { inputValues["host"] = editing.host }
        if let existingVault = editing.vaultSecretName { vaultSecretName = existingVault }
        guard editing.reasonCode == .installationMissing, let raw = editing.installURL,
              let valid = HostAllowlistValidator.validatedHTTPSURL(
                raw, allowlistTemplates: provider.hostAllowlistTemplates, configuredHost: editing.host
              ) else { return }
        appFlowPhase = .install(connection: editing, installURL: valid)
    }

    private func missingInputReason(method: SetupMethodSpec) -> String? {
        for field in method.inputs where field.required && field.id != "vault_secret_name" {
            let value = (inputValues[field.id] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            if value.isEmpty { return "Enter \(field.label.lowercased()) first." }
            if field.kind == .host, HostAllowlistValidator.normalizeHost(value) == nil {
                return "Enter a valid hostname without https:// or a path."
            }
        }
        return nil
    }

    private func credentialBlockedReason(kind: SetupMethodKind) -> String? {
        switch kind {
        case .token: return ephemeralToken.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? "Paste a token first." : nil
        case .vaultReference: return vaultSecretName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? "Enter a secret name first." : nil
        case .appFlow: return nil
        case .unknown: return "This setup method is not supported in this version."
        }
    }
}
