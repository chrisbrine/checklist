import Foundation

enum DeviceProvider: String {
    case github, sentry

    var verificationURL: URL {
        switch self {
        case .github: URL(string: "https://github.com/login/device")!
        case .sentry: URL(string: "https://sentry.io/oauth/device/")!
        }
    }

    static let sentryApplications = URL(string: "https://sentry.io/settings/account/api/applications/")!

    func acceptsClientID(_ id: String) -> Bool {
        // Sentry generates public application IDs as 32 bytes of hex. Keep other fields strict.
        if self == .sentry, id.utf8.count == 64, id.allSatisfy(\.isHexDigit) { return true }
        return (8...64).contains(id.utf8.count) && !SecretShapeDetector.looksLikeSecret(id) && id.allSatisfy {
            $0.isASCII && ($0.isLetter || $0.isNumber || $0 == "-" || $0 == ".")
        }
    }

    var permissions: String {
        switch self {
        case .github:
            "GitHub’s repo and read:org permissions let Checklist read organization membership and read and write private repository contents."
        case .sentry:
            "Sentry may limit each authorization to one organization. Approve access on Sentry’s site."
        }
    }
}

private enum DeviceFailure: Error {
    case unavailable, denied, expired, invalidReply, disabled, invalidClient, registrationRejected
}

@MainActor
extension AddAccountViewModel {
    // The local option precedes the manifest methods. Their indexes and wire values stay unchanged.
    static let deviceMethodIndex = -1
    var deviceProvider: DeviceProvider? { selectedProvider.flatMap { DeviceProvider(rawValue: $0.id) } }
    var usesDeviceAuthorization: Bool { deviceProvider != nil && selectedMethodIndex == Self.deviceMethodIndex }

    var deviceBlockedReason: String? {
        if deviceTask != nil { return "Waiting for approval…" }
        guard needsDeviceClientID else { return nil }
        return deviceProvider?.acceptsClientID(deviceClientID) == true ? nil : "Enter a public OAuth client ID."
    }

    @discardableResult
    func beginDeviceAuthorization() -> Task<Void, Never>? {
        guard usesDeviceAuthorization, let provider = selectedProvider, let service = deviceProvider,
              connectBlockedReason == nil, step == .connect else { return nil }
        outcome = .idle
        generation &+= 1
        let request = generation
        let task = Task { await authorize(provider, service: service, request: request) }
        deviceTask = task
        return task
    }

    func cancelDeviceAuthorization() {
        deviceTask?.cancel()
        deviceTask = nil
        clearDeviceCode()
    }

    private func clearDeviceCode() {
        expiryTask?.cancel()
        expiryTask = nil
        deviceCode = nil
    }

    private func authorize(_ provider: IntegrationProviderManifest, service: DeviceProvider, request: Int) async {
        defer {
            if generation == request { clearDeviceCode(); deviceTask = nil }
        }
        do {
            let handle = try await approvedHandle(service)
            guard isCurrent(request) else { return }
            clearDeviceCode()
            // Device approval has ended. Screen lock can cancel a grant, never the signed write.
            deviceTask = nil
            outcome = .checking
            let response = try await finalizeAccount(provider: provider, method: .token, credentialHandle: handle, vaultName: nil)
            guard isCurrent(request) else { return }
            await connected(response)
        } catch {
            guard isCurrent(request) else { return }
            if case .checking = outcome { handleSubmissionError(error, methodKind: .token) }
            else { deviceFailure(error) }
        }
    }

    private func approvedHandle(_ service: DeviceProvider) async throws -> String {
        let suppliedID = needsDeviceClientID ? deviceClientID : ""
        let start = suppliedID.isEmpty ? "start" : "start:" + suppliedID
        deviceClientID = ""
        var request = CredentialStageRequest(providerID: service.rawValue, methodKind: .oauthStart,
                                             secretPayload: start, host: effectiveHost)
        var deadline = Date.distantFuture
        while true {
            try Task.checkCancellation()
            guard Date.now < deadline else { throw DeviceFailure.expired }
            let reply = try await client.stageCredential(request)
            try Task.checkCancellation()
            guard Date.now < deadline else { throw DeviceFailure.expired }
            guard let oauth = reply.oauth else {
                return try validatedHandle(reply, for: request)
            }
            if oauth.status == "device_flow_disabled" { deviceClientID = suppliedID }
            let pending = try pendingAuthorization(oauth, reply: reply)
            deadline = min(deadline, pending.expiry)
            scheduleExpiry(deadline)
            deviceCode = pending.code
            if request.methodKind == .oauthStart { openURL(service.verificationURL) }
            request.methodKind = .oauthPoll
            request.secretPayload = pending.handle
            try await waitForPoll(pending.interval)
        }
    }

    private func validatedHandle(_ reply: CredentialStageResponse, for request: CredentialStageRequest) throws -> String {
        guard request.methodKind == .oauthPoll, !reply.credentialHandle.isEmpty,
              reply.credentialHandle != request.secretPayload, let expiry = reply.expiresAt,
              expiry > .now else { throw DeviceFailure.invalidReply }
        return reply.credentialHandle
    }

    private func pendingAuthorization(
        _ oauth: DeviceAuthorizationReply, reply: CredentialStageResponse
    ) throws -> (handle: String, code: String, interval: Int, expiry: Date) {
        try requirePending(oauth.status)
        guard reply.credentialHandle.isEmpty, let expiry = reply.expiresAt,
              let handle = oauth.pollHandle, !handle.isEmpty, let interval = oauth.interval, interval > 0,
              let code = oauth.userCode, code != handle, validUserCode(code)
        else { throw DeviceFailure.invalidReply }
        guard expiry > .now else { throw DeviceFailure.expired }
        return (handle, code, interval, expiry)
    }

    private func requirePending(_ status: String) throws {
        switch status {
        case "unavailable": throw DeviceFailure.unavailable
        case "device_flow_disabled": throw DeviceFailure.disabled
        case "invalid_client": throw DeviceFailure.invalidClient
        case "registration_rejected": throw DeviceFailure.registrationRejected
        case "expired": throw DeviceFailure.expired
        case "denied": throw DeviceFailure.denied
        case "pending": break
        default: throw DeviceFailure.invalidReply
        }
    }

    private func validUserCode(_ code: String) -> Bool {
        (6...20).contains(code.utf8.count) && code.allSatisfy {
            $0.isASCII && ($0.isUppercase || $0.isNumber || $0 == "-")
        }
    }

    private func scheduleExpiry(_ deadline: Date) {
        expiryTask?.cancel()
        expiryTask = Task { [weak self] in
            do { try await Task.sleep(for: .seconds(deadline.timeIntervalSinceNow)) }
            catch { return }
            guard !Task.isCancelled else { return }
            self?.cancelDeviceAuthorization()
            self?.deviceFailure(DeviceFailure.expired)
        }
    }

    private func registrationGuidance(_ error: Error) -> String {
        let provider = selectedProvider?.displayName ?? "The provider"
        if !needsDeviceClientID {
            return "\(provider) rejected the server’s OAuth registration. Check its client ID and device flow settings."
        }
        if deviceProvider == .sentry {
            return "Sentry rejected the app. Copy the Client ID of a Public application. A Confidential application requires a secret and cannot be used here."
        }
        if case DeviceFailure.invalidClient = error {
            return "\(provider) rejected the client ID. Copy the public Client ID from your existing OAuth app and try again."
        }
        if case DeviceFailure.disabled = error {
            return "GitHub says device flow is off. Open your OAuth app, select Enable Device Flow, save, then authorize again."
        }
        return "GitHub rejected the request. Check the Client ID and Enable Device Flow setting on your existing OAuth app."
    }

    private func deviceFailure(_ error: Error) {
        let message: String
        switch error {
        case DeviceFailure.denied: message = "Authorization was declined. Start again or choose another method."
        case DeviceFailure.expired: message = "The code expired. Start again to get a new one."
        case DeviceFailure.disabled, DeviceFailure.invalidClient, DeviceFailure.registrationRejected:
            message = registrationGuidance(error)
        case DeviceFailure.unavailable:
            needsDeviceClientID = true
            message = "Complete setup with a public Client ID, then choose Authorize."
        case IntegrationsClientError.featureUnavailable,
             IntegrationsClientError.refused(400, _, _, _), IntegrationsClientError.refused(404, _, _, _),
             IntegrationsClientError.refused(422, _, _, _):
            message = "OAuth needs setup on the Checklist server. Use the \(tokenMethodLabel) tab or ask the server administrator to enable it."
        default: message = "Checklist couldn’t finish authorization. Try again or use the \(tokenMethodLabel) tab."
        }
        outcome = .failed(message)
        announce(message)
    }
}
