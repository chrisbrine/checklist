import Foundation

/// Generic client category glyph selector (`docs/external-integrations.md` §1.2, §7.6).
public enum ProviderCategory: String, Codable, Equatable, Hashable, Sendable, CaseIterable {
    case codeHost = "code_host", errorMonitor = "error_monitor", issueTracker = "issue_tracker", other
    public init(from decoder: any Decoder) throws {
        self = Self(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .other
    }
    public var symbolName: String {
        switch self {
        case .codeHost: "chevron.left.forwardslash.chevron.right"
        case .errorMonitor: "waveform.path.ecg"
        case .issueTracker: "list.bullet.rectangle"
        case .other: "link"
        }
    }
}

public struct DisplayNoun: Codable, Equatable, Hashable, Sendable {
    public var singular: String
    public var plural: String
    public init(singular: String, plural: String) { self.singular = singular; self.plural = plural }
    public func form(for count: Int) -> String { count == 1 ? singular : plural }
}

public enum HostMode: String, Codable, Equatable, Hashable, Sendable {
    case fixed, configurable
    public init(from decoder: any Decoder) throws {
        self = Self(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .fixed
    }
}

public struct ProviderHostConfig: Codable, Equatable, Hashable, Sendable {
    public var mode: HostMode
    public var defaultHost: String?
    enum CodingKeys: String, CodingKey { case mode; case defaultHost = "default_host" }
    public init(mode: HostMode, defaultHost: String? = nil) { self.mode = mode; self.defaultHost = defaultHost }
}

public struct ApiVersionPin: Codable, Equatable, Hashable, Sendable {
    public var headerName: String?
    public var versionValue: String
    enum CodingKeys: String, CodingKey { case headerName = "header_name", versionValue = "version_value" }
    public init(headerName: String? = nil, versionValue: String) { self.headerName = headerName; self.versionValue = versionValue }
}

public struct ProviderCapabilities: Codable, Equatable, Hashable, Sendable {
    public var intake = true, fullFetch = true, attachments = false, comment = true
    public var close = false, closeNotPlanned = false, reopen = false, resolve = false
    public var resolveInCommit = false, resolveInNextRelease = false, unresolve = false
    public var counts = false, visibility = false, webhookNudge = false, conditionalEtag = false, crossSourceRefs = false

    enum CodingKeys: String, CodingKey {
        case intake, attachments, comment, close, reopen, resolve, unresolve, counts, visibility
        case fullFetch = "full_fetch", closeNotPlanned = "close_not_planned"
        case resolveInCommit = "resolve_in_commit", resolveInNextRelease = "resolve_in_next_release"
        case webhookNudge = "webhook_nudge", conditionalEtag = "conditional_etag", crossSourceRefs = "cross_source_refs"
    }

    public init() {}

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        intake = c.bool(.intake); fullFetch = c.bool(.fullFetch); attachments = c.bool(.attachments)
        comment = c.bool(.comment); close = c.bool(.close); closeNotPlanned = c.bool(.closeNotPlanned)
        reopen = c.bool(.reopen); resolve = c.bool(.resolve); resolveInCommit = c.bool(.resolveInCommit)
        resolveInNextRelease = c.bool(.resolveInNextRelease); unresolve = c.bool(.unresolve)
        counts = c.bool(.counts); visibility = c.bool(.visibility); webhookNudge = c.bool(.webhookNudge)
        conditionalEtag = c.bool(.conditionalEtag); crossSourceRefs = c.bool(.crossSourceRefs)
    }

    public var supportsWriteBack: Bool { comment || close || closeNotPlanned || resolve || reopen || unresolve }
}

public enum SetupMethodKind: Equatable, Hashable, Sendable, Codable {
    case appFlow, token, vaultReference, unknown(String)
    public var wireValue: String {
        switch self {
        case .appFlow: "app_flow"; case .token: "token"
        case .vaultReference: "vault_reference"; case .unknown(let raw): raw
        }
    }
    public init(from decoder: any Decoder) throws {
        switch try decoder.singleValueContainer().decode(String.self) {
        case "app_flow": self = .appFlow
        case "token": self = .token
        case "vault_reference": self = .vaultReference
        case let raw: self = .unknown(raw)
        }
    }
    public func encode(to encoder: any Encoder) throws {
        var c = encoder.singleValueContainer(); try c.encode(wireValue)
    }
}

public enum SetupInputKind: String, Codable, Equatable, Hashable, Sendable {
    case text, host
    public init(from decoder: any Decoder) throws {
        self = Self(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .text
    }
}

public struct SetupInputField: Codable, Equatable, Hashable, Identifiable, Sendable {
    public var id: String, label: String, kind: SetupInputKind = .text
    public var required = false, placeholder = "", help = ""
    public init(id: String, label: String, kind: SetupInputKind = .text, required: Bool = false) {
        self.id = id; self.label = label; self.kind = kind; self.required = required
    }
}

public struct SettingsPageTemplate: Codable, Equatable, Hashable, Sendable {
    public var label: String, urlTemplate: String
    enum CodingKeys: String, CodingKey { case label; case urlTemplate = "url_template" }
    public init(label: String, urlTemplate: String) { self.label = label; self.urlTemplate = urlTemplate }
}

public struct ProviderPermission: Codable, Equatable, Hashable, Identifiable, Sendable {
    public var id: String { "\(name)::\(level)" }
    public var name: String, level: String, reason: String, required = true
    public init(name: String, level: String, reason: String, required: Bool = true) {
        self.name = name; self.level = level; self.reason = reason; self.required = required
    }
}

extension KeyedDecodingContainer {
    package func bool(_ key: Key, default fallback: Bool = false) -> Bool {
        (try? decodeIfPresent(Bool.self, forKey: key)) ?? fallback
    }
    package func int(_ key: Key, default fallback: Int = 0) -> Int {
        (try? decodeIfPresent(Int.self, forKey: key)) ?? fallback
    }
    package func str(_ key: Key, default fallback: String = "") -> String {
        (try? decodeIfPresent(String.self, forKey: key)) ?? fallback
    }
}
