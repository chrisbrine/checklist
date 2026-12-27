import Foundation

/// Token staging, vault submission, and lost-reply receipt recovery for `AddAccountViewModel` (§2.3, §7.1).
@MainActor
public extension AddAccountViewModel {
    func submitCredential() async {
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
        outcome = .checking
        do {
            let result = try await client.recoverCommandReceipt(commandID: commandID)
            applyLostReplyOutcome(result, commandID: commandID, methodKind: methodKind)
        } catch {
            let msg = methodKind == .token ? "Checklist is not sure the token arrived." : "Checklist is not sure this change arrived."
            outcome = .lostReply(commandID: commandID, message: msg, methodKind: methodKind)
            announce(msg)
        }
    }

    private func applyLostReplyOutcome(_ result: CommandRecoveryOutcome, commandID: String, methodKind: SetupMethodKind) {
        switch result {
        case .committed:
            if let editingConnection {
                outcome = .connected(connection: editingConnection, scopeCount: nil)
                announce("Connected as \(editingConnection.accountDisplay).")
            } else {
                let msg = "Connected. Close this sheet to view the account."
                outcome = .recoveredSuccess(msg); announce(msg)
            }
        case .pending:
            let msg = methodKind == .token ? "Checklist is not sure the token arrived." : "Checklist is not sure this change arrived."
            outcome = .lostReply(commandID: commandID, message: msg, methodKind: methodKind); announce(msg)
        case .absent:
            let msg = absentReceiptCopy(for: methodKind)
            outcome = .failed(msg); announce(msg)
        case .rejected:
            let msg = methodKind == .token
                ? "The token was refused. Paste a new token and try again."
                : "The server refused this connection. Review your details and try again."
            outcome = .failed(msg); announce(msg)
        }
    }

    private func absentReceiptCopy(for methodKind: SetupMethodKind) -> String {
        switch methodKind {
        case .token: "Paste the token again."
        case .vaultReference: "The server did not receive the request. Try connecting again."
        case .appFlow: "The server did not receive the request. Start browser setup again."
        case .unknown: "Try connecting again."
        }
    }

    private func submitToken(provider: IntegrationProviderManifest) async {
        let tokenCopy = ephemeralToken.trimmingCharacters(in: .whitespacesAndNewlines)
        clearEphemeralToken()
        guard !tokenCopy.isEmpty else { return }

        outcome = .checking
        do {
            let staged = try await client.stageCredential(
                CredentialStageRequest(providerID: provider.id, methodKind: .token, secretPayload: tokenCopy, host: effectiveHost)
            )
            let response = try await finalizeAccount(provider: provider, method: .token, credentialHandle: staged.credentialHandle, vaultName: nil)
            outcome = .connected(connection: response.connection, scopeCount: response.readableScopeCount)
            announce("Connected as \(response.connection.accountDisplay).")
        } catch {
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
        outcome = .checking
        do {
            let response = try await finalizeAccount(provider: provider, method: .vaultReference, credentialHandle: nil, vaultName: name)
            outcome = .connected(connection: response.connection, scopeCount: response.readableScopeCount)
            announce("Connected as \(response.connection.accountDisplay).")
        } catch {
            handleSubmissionError(error, methodKind: .vaultReference)
        }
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
            return try await client.editConnection(req)
        }
        var req = ConnectAccountRequest(
            providerID: provider.id, setupMethod: method, credentialHandle: credentialHandle, vaultSecretName: vaultName
        )
        req.host = effectiveHost
        return try await client.connect(req)
    }

    internal func handleSubmissionError(_ error: Error, methodKind: SetupMethodKind) {
        if let wire = error as? IntegrationsClientError {
            if let commandID = wire.uncertainCommandID {
                let text = methodKind == .token ? "Checklist is not sure the token arrived." : "Checklist is not sure this change arrived."
                outcome = .lostReply(commandID: commandID, message: text, methodKind: methodKind)
                announce(text); return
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
