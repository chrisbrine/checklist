import Foundation

/// Token staging, vault submission, and lost-reply receipt recovery for `AddAccountViewModel` (§2.3, §7.1).
@MainActor
public extension AddAccountViewModel {
    func submitCredential() async {
        if usesDeviceAuthorization {
            guard !Task.isCancelled, let task = beginDeviceAuthorization() else { return }
            await withTaskCancellationHandler { await task.value } onCancel: { task.cancel() }
            return
        }
        guard let provider = selectedProvider, let method = currentMethod, connectBlockedReason == nil else { return }
        switch method.kind {
        case .token: await submitToken(provider: provider)
        case .vaultReference: await submitVault(provider: provider)
        case .appFlow: await startAppFlow()
        case .unknown: outcome = .failed("This setup method is not supported in this version.")
        }
    }

    func checkLostReplyReceipt() async {
        guard case .lostReply(let commandID, _, let methodKind) = outcome else { return }
        let request = generation
        outcome = .checking
        do {
            let (result, account) = try await accountCommand {
                try await client.recoverAccount(commandID: commandID)
            }
            guard isCurrent(request) else { return }
            if result == .committed, let account {
                await connected(account)
            } else {
                await applyLostReplyOutcome(result, commandID: commandID, methodKind: methodKind)
            }
        } catch {
            guard isCurrent(request) else { return }
            showUncertainReceipt(commandID, methodKind)
        }
    }

    private func applyLostReplyOutcome(_ result: CommandRecoveryOutcome, commandID: String, methodKind: SetupMethodKind) async {
        switch result {
        case .committed:
            if let editingConnection, editingConnection.state != .revoked {
                await connected(.init(connection: editingConnection))
            } else {
                organizations = .idle
                let msg = "Connected. Close this sheet to view the account."
                outcome = .recoveredSuccess(msg); announce(msg)
            }
        case .pending:
            showUncertainReceipt(commandID, methodKind)
        case .absent:
            let msg = absentReceiptCopy(for: methodKind)
            outcome = .failed(msg); announce(msg)
        case .rejected:
            let msg = methodKind == .token && !usesDeviceAuthorization
                ? "The token was refused. Paste a new token and try again."
                : "The server refused this connection. Review your details and try again."
            outcome = .failed(msg); announce(msg)
        }
    }

    private func showUncertainReceipt(_ commandID: String, _ methodKind: SetupMethodKind) {
        let message = methodKind == .token && !usesDeviceAuthorization
            ? "Checklist is not sure the token arrived." : "Checklist is not sure this change arrived."
        outcome = .lostReply(commandID: commandID, message: message, methodKind: methodKind)
        announce(message)
    }

    private func absentReceiptCopy(for methodKind: SetupMethodKind) -> String {
        switch methodKind {
        case .token: usesDeviceAuthorization ? "Start authorization again." : "Paste the token again."
        case .vaultReference: "The server did not receive the request. Try connecting again."
        case .appFlow: "The server did not receive the request. Start browser setup again."
        case .unknown: "Try connecting again."
        }
    }

    private func submitToken(provider: IntegrationProviderManifest) async {
        let tokenCopy = ephemeralToken.trimmingCharacters(in: .whitespacesAndNewlines)
        clearEphemeralToken()
        guard !tokenCopy.isEmpty else { return }

        let request = generation
        outcome = .checking
        do {
            let staged = try await client.stageCredential(
                CredentialStageRequest(providerID: provider.id, methodKind: .token, secretPayload: tokenCopy, host: effectiveHost)
            )
            guard isCurrent(request) else { return }
            guard staged.oauth == nil, !staged.credentialHandle.isEmpty else { throw IntegrationsClientError.invalidResponse }
            let response = try await finalizeAccount(provider: provider, method: .token, credentialHandle: staged.credentialHandle, vaultName: nil)
            guard isCurrent(request) else { return }
            await connected(response)
        } catch {
            guard isCurrent(request) else { return }
            handleSubmissionError(error, methodKind: .token)
        }
    }

    private func submitVault(provider: IntegrationProviderManifest) async {
        let name = vaultSecretName.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty else { return }
        if SecretShapeDetector.looksLikeSecret(name) {
            vaultSecretName = ""
            let msg = IntegrationCopy.tokenInVaultWarning(tokenMethodLabel: tokenMethodLabel)
            vaultWarning = msg; announce(msg); return
        }
        let request = generation
        outcome = .checking
        do {
            let response = try await finalizeAccount(provider: provider, method: .vaultReference, credentialHandle: nil, vaultName: name)
            guard isCurrent(request) else { return }
            await connected(response)
        } catch {
            guard isCurrent(request) else { return }
            handleSubmissionError(error, methodKind: .vaultReference)
        }
    }

    private func accountCommand<Result: Sendable>(_ perform: () async throws -> Result) async rethrows -> Result {
        let request = generation
        accountCommandGeneration = request
        organizations = .idle
        defer {
            if accountCommandGeneration == request { accountCommandGeneration = nil }
        }
        return try await perform()
    }

    internal func finalizeAccount(
        provider: IntegrationProviderManifest,
        method: SetupMethodKind,
        credentialHandle: String?,
        vaultName: String?
    ) async throws -> ConnectAccountResponse {
        if let existing = editingConnection, existing.state != .revoked {
            var req = EditConnectionRequest(connectionID: existing.id, expectedRevision: existing.revision)
            req.credentialHandle = credentialHandle
            req.vaultSecretName = vaultName
            return try await accountCommand { try await client.editConnection(req) }
        }
        var req = ConnectAccountRequest(
            providerID: provider.id, setupMethod: method, credentialHandle: credentialHandle, vaultSecretName: vaultName
        )
        req.host = effectiveHost
        return try await accountCommand { try await client.connect(req) }
    }

    internal func handleSubmissionError(_ error: Error, methodKind: SetupMethodKind) {
        if let wire = error as? IntegrationsClientError {
            if let commandID = wire.uncertainCommandID {
                showUncertainReceipt(commandID, methodKind)
                return
            }
            if applyRefusalOutcome(wire) { return }
        }
        let msg = IntegrationCopy.clientErrorMessage(error, tokenMethodLabel: tokenMethodLabel)
        outcome = .failed(msg); announce(msg)
    }

    private func applyRefusalOutcome(_ wire: IntegrationsClientError) -> Bool {
        guard let details = wire.refusalDetails else { return false }
        if details.reasonCode == .permissionMissing || !details.missingPermissions.isEmpty {
            outcome = .missingPermissions(missing: details.missingPermissions, settingsURL: resolvedSettingsPageURL)
            announce("Missing permission: \(details.missingPermissions.joined(separator: ", ")).")
            return true
        }
        guard let code = details.reasonCode, let provider = selectedProvider else { return false }
        var ctx = ReasonMessageContext(providerName: provider.displayName, scopeNoun: provider.scopeNoun.singular)
        ctx.missingPermissions = details.missingPermissions
        let msg = IntegrationCopy.reasonMessage(code, context: ctx)
        outcome = .failed(msg); announce(msg)
        return true
    }
}
