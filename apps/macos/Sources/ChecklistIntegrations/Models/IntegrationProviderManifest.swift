import Foundation

public struct SetupMethodSpec: Codable, Equatable, Hashable, Identifiable, Sendable {
    public var id: String { "\(kind.wireValue)::\(label)" }
    public var kind: SetupMethodKind, label: String, attribution: String
    public var inputs: [SetupInputField] = [], steps: [String] = []
    public var settingsPage: SettingsPageTemplate?, permissions: [ProviderPermission] = [], expiryNote: String?

    enum CodingKeys: String, CodingKey {
        case kind, label, attribution, inputs, steps, permissions
        case settingsPage = "settings_page", expiryNote = "expiry_note"
    }

    public init(kind: SetupMethodKind, label: String, attribution: String) {
        self.kind = kind; self.label = label; self.attribution = attribution
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        kind = try c.decode(SetupMethodKind.self, forKey: .kind)
        label = try c.decode(String.self, forKey: .label); attribution = try c.decode(String.self, forKey: .attribution)
        inputs = try c.decodeIfPresent([SetupInputField].self, forKey: .inputs) ?? []
        steps = try c.decodeIfPresent([String].self, forKey: .steps) ?? []
        settingsPage = try c.decodeIfPresent(SettingsPageTemplate.self, forKey: .settingsPage)
        permissions = try c.decodeIfPresent([ProviderPermission].self, forKey: .permissions) ?? []
        expiryNote = try c.decodeIfPresent(String.self, forKey: .expiryNote)
    }
}

public struct ProviderActionSpec: Codable, Equatable, Hashable, Identifiable, Sendable {
    public var id: String, label: String, help: String, defaultEnabled: Bool
    enum CodingKeys: String, CodingKey { case id, label, help, defaultEnabled = "default_enabled" }
    public init(id: String, label: String, help: String, defaultEnabled: Bool) {
        self.id = id; self.label = label; self.help = help; self.defaultEnabled = defaultEnabled
    }
}

public struct RateLimitHints: Codable, Equatable, Hashable, Sendable {
    public var maxConcurrentRequests = 2, defaultPageSize = 50
    public var supportsEtag = false, respectsRetryAfter = true, resetHeader: String?
    enum CodingKeys: String, CodingKey {
        case maxConcurrentRequests = "max_concurrent_requests", defaultPageSize = "default_page_size"
        case supportsEtag = "supports_etag", respectsRetryAfter = "respects_retry_after", resetHeader = "reset_header"
    }
}

/// Complete server-owned metadata manifest for one registered integration provider (§1.2).
public struct IntegrationProviderManifest: Codable, Equatable, Hashable, Identifiable, Sendable {
    public var id: String, registryVersion = 1, adapterVersion = "0.1.0", enabled = true
    public var displayName: String, summary: String, category: ProviderCategory
    public var itemNoun = DisplayNoun(singular: "issue", plural: "issues")
    public var scopeNoun = DisplayNoun(singular: "repository", plural: "repositories")
    public var scopePlaceholder = "owner/repo", defaultTriageName = "External issues"
    public var host = ProviderHostConfig(mode: .fixed), hostAllowlistTemplates: [String] = []
    public var apiVersionPin = ApiVersionPin(versionValue: "v1"), credentialKinds: [String] = []
    public var capabilities = ProviderCapabilities(), setupMethods: [SetupMethodSpec] = []
    public var actions: [ProviderActionSpec] = [], stateLabels: [String: String] = [:], rateLimitHints: RateLimitHints?

    enum CodingKeys: String, CodingKey {
        case id, enabled, summary, category, host, capabilities, actions
        case registryVersion = "registry_version", adapterVersion = "adapter_version"
        case displayName = "display_name", itemNoun = "item_noun", scopeNoun = "scope_noun"
        case scopePlaceholder = "scope_placeholder", defaultTriageName = "default_triage_name"
        case hostAllowlistTemplates = "host_allowlist_templates", apiVersionPin = "api_version_pin"
        case credentialKinds = "credential_kinds", setupMethods = "setup_methods"
        case stateLabels = "state_labels", rateLimitHints = "rate_limit_hints"
    }

    public init(id: String, displayName: String, summary: String, category: ProviderCategory) {
        self.id = id; self.displayName = displayName; self.summary = summary; self.category = category
    }

    public func isActionSupported(_ actionID: String) -> Bool {
        switch actionID {
        case "close_on_done": capabilities.close
        case "resolve_on_done": capabilities.resolve
        case "comment_on_cancel": capabilities.comment
        case "close_on_cancel": capabilities.closeNotPlanned || capabilities.close
        case "unresolve_on_reopen": capabilities.unresolve
        case "reopen_on_reopen": capabilities.reopen
        default: capabilities.supportsWriteBack
        }
    }

    public var supportedActions: [ProviderActionSpec] { actions.filter { isActionSupported($0.id) } }

    public func methodLabel(for kind: SetupMethodKind?) -> String? {
        guard let kind else { return nil }
        return setupMethods.first(where: { $0.kind == kind })?.label
    }

    public var tokenMethodLabel: String {
        setupMethods.first(where: { $0.kind == .token })?.label ?? "Token"
    }
}

/// Validates outbound `https://` URLs against a provider manifest's host allowlist (§1.2, §7.5).
/// Supports optional `:port` on configurable hosts and refuses unverified hosts.
public enum HostAllowlistValidator {
    public static func validatedHTTPSURL(_ rawURL: String, allowlistTemplates: [String], configuredHost: String?) -> URL? {
        guard let parsed = parseHTTPSURL(rawURL),
              matchesAllowlist(hostWithPort: parsed.hostWithPort, host: parsed.host, templates: allowlistTemplates, configuredHost: configuredHost) else {
            return nil
        }
        return parsed.url
    }

    /// Strict external item URL check: requires either a provider manifest allowlist OR an explicit `allowedHost` (§E #26).
    public static func validatedExternalItemURL(
        _ rawURL: String,
        manifest: IntegrationProviderManifest? = nil,
        allowedHost: String? = nil
    ) -> URL? {
        guard let parsed = parseHTTPSURL(rawURL) else { return nil }
        if let manifest {
            let configured = normalizeHost(allowedHost ?? manifest.host.defaultHost)
            return matchesAllowlist(
                hostWithPort: parsed.hostWithPort, host: parsed.host,
                templates: manifest.hostAllowlistTemplates, configuredHost: configured
            ) ? parsed.url : nil
        }
        guard let allowed = normalizeHost(allowedHost), !allowed.isEmpty else { return nil }
        return matchesAuthority(hostWithPort: parsed.hostWithPort, host: parsed.host, pattern: allowed) ? parsed.url : nil
    }

    public static func resolvedSettingsURL(
        template: String,
        inputs: [String: String],
        manifest: IntegrationProviderManifest,
        configuredHost: String?
    ) -> URL? {
        var resolved = template
        for (key, value) in inputs {
            let trimmed = value.trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed.isEmpty { continue }
            let encoded = key == "host" ? (normalizeHost(trimmed) ?? "") : (trimmed.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed) ?? "")
            resolved = resolved.replacingOccurrences(of: "{\(key)}", with: encoded)
        }
        guard !resolved.contains("{"), !resolved.contains("}") else { return nil }
        let host = normalizeHost(configuredHost ?? inputs["host"] ?? manifest.host.defaultHost)
        return validatedHTTPSURL(resolved, allowlistTemplates: manifest.hostAllowlistTemplates, configuredHost: host)
    }

    public static func matchesAllowlist(
        hostWithPort: String,
        host: String,
        templates: [String],
        configuredHost: String?
    ) -> Bool {
        let lowerHost = host.lowercased(), lowerAuthority = hostWithPort.lowercased()
        let normalizedConfigured = normalizeHost(configuredHost)
        return templates.contains { raw in
            let pattern = raw.lowercased().trimmingCharacters(in: .whitespacesAndNewlines)
            if pattern == "{host}" {
                guard let normalizedConfigured else { return false }
                return matchesAuthority(hostWithPort: lowerAuthority, host: lowerHost, pattern: normalizedConfigured)
            }
            if pattern.hasPrefix("*.") {
                let suffix = String(pattern.dropFirst(1))
                return lowerHost.hasSuffix(suffix) && lowerHost.count > suffix.count
            }
            return matchesAuthority(hostWithPort: lowerAuthority, host: lowerHost, pattern: pattern)
        }
    }

    /// Normalizes a hostname with optional `:port` (refusing schemes, paths, userinfo or invalid ports).
    public static func normalizeHost(_ raw: String?) -> String? {
        guard let raw else { return nil }
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let forbidden = ["://", "/", "?", "#", "@", " "]
        guard !trimmed.isEmpty, !forbidden.contains(where: { trimmed.contains($0) }) else { return nil }
        let parts = trimmed.split(separator: ":", omittingEmptySubsequences: false)
        if parts.count == 2 {
            guard !parts[0].isEmpty, let port = Int(parts[1]), (1...65535).contains(port) else { return nil }
            return trimmed
        }
        return parts.count == 1 ? trimmed : nil
    }

    private static func matchesAuthority(hostWithPort: String, host: String, pattern: String) -> Bool {
        if pattern.contains(":") { return hostWithPort == pattern }
        return host == pattern || host.hasSuffix(".\(pattern)")
    }

    private static func parseHTTPSURL(_ rawURL: String) -> (url: URL, host: String, hostWithPort: String)? {
        guard let url = URL(string: rawURL), url.scheme?.lowercased() == "https",
              url.user == nil, url.password == nil,
              let host = url.host?.lowercased(), !host.isEmpty else { return nil }
        let authority = url.port.map { "\(host):\($0)" } ?? host
        return (url, host, authority)
    }
}
