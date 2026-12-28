import Foundation

enum DeviceProvider: String {
    case github, sentry

    var verificationURL: URL {
        switch self {
        case .github: URL(string: "https://github.com/login/device")!
        case .sentry: URL(string: "https://sentry.io/oauth/device/")!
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
    case unavailable, denied, expired, invalidReply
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
        let valid = (8...64).contains(deviceClientID.utf8.count) && deviceClientID.allSatisfy {
            $0.isASCII && ($0.isLetter || $0.isNumber || $0 == "-" || $0 == ".")
        }
        return valid && !SecretShapeDetector.looksLikeSecret(deviceClientID) ? nil : "Enter a public OAuth client ID."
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
        let start = needsDeviceClientID ? "start:" + deviceClientID : "start"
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
                guard request.methodKind == .oauthPoll, !reply.credentialHandle.isEmpty,
                      reply.credentialHandle != request.secretPayload, let expiry = reply.expiresAt,
                      expiry > .now else { throw DeviceFailure.invalidReply }
                return reply.credentialHandle
            }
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

    private func deviceFailure(_ error: Error) {
        let message: String
        switch error {
        case DeviceFailure.denied: message = "Authorization was declined. Start again or choose another method."
        case DeviceFailure.expired: message = "The code expired. Start again to get a new one."
        case DeviceFailure.unavailable:
            needsDeviceClientID = true
            message = "OAuth setup needs a registered client ID. You can also use the \(tokenMethodLabel) tab."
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
