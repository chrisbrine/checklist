import Foundation

/// Device authorization can open only compiled-in destinations, never URLs from a reply.
struct DeviceAuthorization: Sendable {
    struct Link: Sendable {
        let title: String
        let url: URL
    }

    let verificationURL: URL
    let permissions: String
    let applications: Link
    let instructions: [String]
    var registration: Link? = nil
    var acceptsHexApplicationID = false
    let registrationRejected: String
    var invalidClient: String? = nil
    var flowDisabled: String? = nil

    func acceptsClientID(_ id: String) -> Bool {
        if acceptsHexApplicationID, id.utf8.count == 64, id.allSatisfy(\.isHexDigit) { return true }
        return (8...64).contains(id.utf8.count) && !SecretShapeDetector.looksLikeSecret(id) && id.allSatisfy {
            $0.isASCII && ($0.isLetter || $0.isNumber || $0 == "-" || $0 == ".")
        }
    }

    static let github = DeviceAuthorization(
        verificationURL: URL(string: "https://github.com/login/device")!,
        permissions: "GitHub’s repo and read:org permissions let Checklist read organization membership and read and write private repository contents.",
        applications: Link(title: "Open your GitHub OAuth apps ↗", url: URL(string: "https://github.com/settings/developers")!),
        instructions: ["Open the app, check Enable Device Flow and save. Copy its Client ID below."],
        registration: Link(title: "Register a new OAuth app ↗", url: URL(string: "https://github.com/settings/applications/new")!),
        registrationRejected: "GitHub rejected the request. Check the Client ID and Enable Device Flow setting on your existing OAuth app.",
        invalidClient: "GitHub rejected the client ID. Copy the public Client ID from your existing OAuth app and try again.",
        flowDisabled: "GitHub says device flow is off. Open your OAuth app, select Enable Device Flow, save, then authorize again."
    )

    static let sentry = DeviceAuthorization(
        verificationURL: URL(string: "https://sentry.io/oauth/device/")!,
        permissions: "Sentry may limit each authorization to one organization. Approve access on Sentry’s site.",
        applications: Link(title: "Open Sentry Applications ↗", url: URL(string: "https://sentry.io/settings/account/api/applications/")!),
        instructions: [
            "1. Open an existing Public application, or choose Create New Application.",
            "2. For a new app, select **Public** instead of Confidential, then Create Application.",
            "3. Copy the Client ID below. After you authorize, enter the code on Sentry."
        ],
        acceptsHexApplicationID: true,
        registrationRejected: "Sentry rejected the app. Copy the Client ID of a Public application. A Confidential application requires a secret and cannot be used here."
    )
}
