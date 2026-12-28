import Foundation

/// Trusted client behavior only. The server supplies the available providers and methods.
struct ProviderSetup: Sendable {
    var device: DeviceAuthorization? = nil
    var appRegistration: AppRegistration? = nil
    var omitLegacyOrganizationInputs = false

    static let github = ProviderSetup(
        device: .github,
        appRegistration: AppRegistration(
            name: "GitHub", actionURL: URL(string: "https://github.com/settings/apps/new")!,
            signInURL: URL(string: "https://github.com/login")!
        ),
        omitLegacyOrganizationInputs: true
    )
    static let sentry = ProviderSetup(device: .sentry, omitLegacyOrganizationInputs: true)

    static let definitions: [String: ProviderSetup] = ["github": .github, "sentry": .sentry]
}

struct AppRegistration: Sendable {
    let name: String
    let actionURL: URL
    let signInURL: URL

    static func trusted(for url: URL) -> AppRegistration? {
        ProviderSetup.definitions.values.compactMap(\.appRegistration).first {
            $0.actionURL.absoluteString == url.absoluteString
        }
    }
}

extension IntegrationProviderManifest {
    private var setup: ProviderSetup { ProviderSetup.definitions[id] ?? ProviderSetup() }

    var deviceAuthorization: DeviceAuthorization? {
        guard enabled, credentialKinds.contains("oauth_token"), setupMethods.contains(where: { $0.kind == .token })
        else { return nil }
        return setup.device
    }

    var appRegistration: AppRegistration? {
        guard enabled, setupMethods.contains(where: { $0.kind == .appFlow }) else { return nil }
        return setup.appRegistration
    }

    func accountMethod(at index: Int) -> SetupMethodSpec? {
        guard enabled, setupMethods.indices.contains(index) else { return nil }
        var method = setupMethods[index]
        if setup.omitLegacyOrganizationInputs {
            method.inputs.removeAll { $0.id == "org" || $0.id == "organization" }
        }
        if method.kind == .appFlow && appRegistration == nil {
            method.kind = .unknown(method.kind.wireValue)
        }
        return method
    }

    // The registry has no separate discovery flag. Intake uses the shared organization/scope query.
    var supportsDiscovery: Bool { enabled && capabilities.intake }

    var organizationHeading: String {
        category == .codeHost ? "Organizations and personal accounts" : "Organizations"
    }

    var sourceHeading: String {
        let prefix = category == .errorMonitor ? "\(displayName) " : ""
        return "Accessible \(prefix)\(scopeNoun.plural)"
    }
}
