import Foundation

/// App-flow manifest exchange & installation verification extension for `AddAccountViewModel` (§2.3, §7.1 #4).
@MainActor
public extension AddAccountViewModel {
    func startAppFlow() async {
        guard let provider = selectedProvider else { return }
        cancelAppFlow(); outcome = .idle; appFlowInstallStatus = nil
        let receiver = receiverFactory(); activeReceiver = receiver
        do {
            let session = try await receiver.start(manifestActionURL: nil, manifestJSON: nil)
            let start = try await client.startAppFlow(AppFlowStartRequest(
                providerID: provider.id, organization: nonEmptyInput("organization"),
                redirectURL: session.callbackURL.absoluteString, state: session.state
            ))
            guard let manifestURL = HostAllowlistValidator.validatedHTTPSURL(
                start.manifestURL, allowlistTemplates: provider.hostAllowlistTemplates, configuredHost: effectiveHost
            ) else {
                receiver.cancel()
                let msg = "The provider setup link is not allowed."; appFlowPhase = .failed(msg); announce(msg); return
            }
            try receiver.updateManifestPage(actionURL: manifestURL, manifestJSON: start.manifestJSON)
            appFlowPhase = .waiting(launchURL: session.launchURL); openURL(session.launchURL)
            let callback = try await receiver.waitForCallback(); activeReceiver = nil
            await completeAppFlow(provider: provider, code: callback.code)
        } catch let oauthError as LoopbackOAuthError {
            activeReceiver = nil; let msg = appFlowErrorText(oauthError, providerName: provider.displayName)
            appFlowPhase = .failed(msg); announce(msg)
        } catch let wire as IntegrationsClientError where wire.isFeatureUnavailable {
            activeReceiver = nil; let msg = "Browser app setup is not available on this server yet. Use the \(tokenMethodLabel) tab."
            appFlowPhase = .failed(msg); announce(msg)
        } catch {
            activeReceiver = nil; let msg = IntegrationCopy.clientErrorMessage(error, tokenMethodLabel: tokenMethodLabel)
            appFlowPhase = .failed(msg); announce(msg)
        }
    }

    func reopenBrowserForAppFlow() {
        if case .waiting(let launchURL) = appFlowPhase { openURL(launchURL) }
        else if case .install(_, let installURL) = appFlowPhase { openURL(installURL) }
    }

    func cancelAppFlow() {
        appFlowTask?.cancel(); appFlowTask = nil; activeReceiver?.cancel(); activeReceiver = nil
        if case .waiting = appFlowPhase {
            let msg = "Setup canceled. If \(selectedProvider?.displayName ?? "the provider") already created the app, you can delete it there."
            appFlowPhase = .failed(msg); announce(msg)
        }
    }

    /// Re-checks installation when Checklist becomes active or on **I installed it** (no polling timer, §2.3, §C #18).
    func verifyAppInstallation(explicitCheck: Bool = false) async {
        guard case .install(let connection, let installURL) = appFlowPhase, !checkingInstallation else { return }
        checkingInstallation = true; defer { checkingInstallation = false }
        do {
            let response = try await client.editConnection(
                EditConnectionRequest(connectionID: connection.id, expectedRevision: connection.revision, validateOnly: true)
            )
            if response.connection.state == .active {
                appFlowPhase = .ready; appFlowInstallStatus = nil
                outcome = .connected(connection: response.connection, scopeCount: response.readableScopeCount)
                announce("Connected as \(response.connection.accountDisplay).")
            } else {
                appFlowPhase = .install(connection: response.connection, installURL: installURL)
                if explicitCheck {
                    let msg = "Not installed on any \(selectedProvider?.scopeNoun.singular ?? "repository") yet."
                    appFlowInstallStatus = msg; announce(msg)
                }
            }
        } catch {
            let msg = IntegrationCopy.clientErrorMessage(error, tokenMethodLabel: tokenMethodLabel)
            outcome = .failed(msg); announce(msg)
        }
    }

    private func completeAppFlow(provider: IntegrationProviderManifest, code: String) async {
        appFlowPhase = .creating
        do {
            let staged = try await client.stageCredential(
                CredentialStageRequest(providerID: provider.id, methodKind: .appFlowCode, secretPayload: code, host: effectiveHost)
            )
            let response = try await finalizeAccount(provider: provider, method: .appFlow, credentialHandle: staged.credentialHandle, vaultName: nil)
            if response.connection.state == .needsAttention, response.connection.reasonCode == .installationMissing,
               let rawInstall = response.installURL ?? response.connection.installURL,
               let validInstall = HostAllowlistValidator.validatedHTTPSURL(
                rawInstall, allowlistTemplates: provider.hostAllowlistTemplates, configuredHost: effectiveHost
               ) {
                appFlowPhase = .install(connection: response.connection, installURL: validInstall)
                announce("App created. Now choose its \(provider.scopeNoun.plural)."); return
            }
            appFlowPhase = .ready
            outcome = .connected(connection: response.connection, scopeCount: response.readableScopeCount)
            announce("Connected as \(response.connection.accountDisplay).")
        } catch { appFlowPhase = .ready; handleSubmissionError(error, methodKind: .appFlow) }
    }

    private func appFlowErrorText(_ error: LoopbackOAuthError, providerName: String) -> String {
        switch error {
        case .canceled: "Setup canceled. If \(providerName) already created the app, you can delete it there."
        case .timedOut: "\(providerName) did not answer in time. Start again."
        case .stateMismatch: "This reply did not match your request, so Checklist ignored it. Start again."
        case .invalidManifestURL: "The provider setup link is not allowed."
        case .listenerFailed, .alreadyCompleted: "Could not start browser setup. Start again."
        }
    }

    private func nonEmptyInput(_ key: String) -> String? {
        let value = (inputValues[key] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        return value.isEmpty ? nil : value
    }
}
