import Foundation

public enum ExternalVisibility: String, Codable, Equatable, Hashable, Sendable {
    case `public`, `private`, unknown
    public init(from decoder: any Decoder) throws {
        self = Self(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .unknown
    }
}

public enum EpicMode: String, Codable, Equatable, Hashable, Sendable {
    case existing, createOnFirstItem = "create_on_first_item"
    public init(from decoder: any Decoder) throws {
        self = Self(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .createOnFirstItem
    }
}

public enum StartMode: String, Codable, Equatable, Hashable, Sendable, CaseIterable {
    case allOpen = "all_open", onlyNew = "only_new"
    public init(from decoder: any Decoder) throws {
        self = Self(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .allOpen
    }
}

public enum LinkState: String, Codable, Equatable, Hashable, Sendable {
    case active, pausedRestore = "paused_restore", noAccount = "no_account"
    public init(from decoder: any Decoder) throws {
        self = Self(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .active
    }
}

public enum LinkHealthState: String, Codable, Equatable, Hashable, Sendable {
    case healthy, needsAttention = "needs_attention"
    public init(from decoder: any Decoder) throws {
        self = Self(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .healthy
    }
}

public enum WriteBackCommentStyle: String, Codable, Equatable, Hashable, Sendable, CaseIterable {
    case agentNoteOrFixed = "agent_note_or_fixed", fixedOnly = "fixed_only"
    public init(from decoder: any Decoder) throws {
        self = Self(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .agentNoteOrFixed
    }
}

/// Matches server `write_back_config` flat JSON object (`commands/write_back.rs` — zero `action_toggles` key).
public struct LinkWriteBackConfig: Codable, Equatable, Hashable, Sendable {
    private static let allowedBoolKeys: Set<String> = [
        "close_on_done", "resolve_on_done", "comment_on_cancel",
        "close_on_cancel", "reopen_on_reopen", "unresolve_on_reopen",
    ]
    public var commentStyle: WriteBackCommentStyle = .agentNoteOrFixed
    public var resolvePreference: String?
    public var flags: [String: Bool] = [:]

    public var closeOnDone: Bool {
        get { flags["close_on_done"] ?? flags["resolve_on_done"] ?? true }
        set { flags["close_on_done"] = newValue }
    }

    public init() {}

    public func isEnabled(actionID: String, defaultEnabled: Bool) -> Bool {
        flags[actionID] ?? defaultEnabled
    }

    public mutating func setEnabled(_ enabled: Bool, actionID: String) {
        guard Self.allowedBoolKeys.contains(actionID) else { return }
        flags[actionID] = enabled
    }

    public init(from decoder: any Decoder) throws {
        let container = try decoder.container(keyedBy: DynamicCodingKey.self)
        for key in container.allKeys {
            if key.stringValue == "comment_style",
               let style = try? container.decode(WriteBackCommentStyle.self, forKey: key) {
                commentStyle = style
            } else if key.stringValue == "resolve_preference",
                      let pref = try? container.decode(String.self, forKey: key) {
                resolvePreference = pref
            } else if Self.allowedBoolKeys.contains(key.stringValue),
                      let val = try? container.decode(Bool.self, forKey: key) {
                flags[key.stringValue] = val
            }
        }
    }

    public func encode(to encoder: any Encoder) throws {
        var container = encoder.container(keyedBy: DynamicCodingKey.self)
        for key in flags.keys.sorted() where Self.allowedBoolKeys.contains(key) {
            if let value = flags[key] { try container.encode(value, forKey: DynamicCodingKey(key)) }
        }
        try container.encode(commentStyle, forKey: DynamicCodingKey("comment_style"))
        if let resolvePreference {
            try container.encode(resolvePreference, forKey: DynamicCodingKey("resolve_preference"))
        }
    }
}

private struct DynamicCodingKey: CodingKey {
    var stringValue: String
    var intValue: Int? { nil }
    init(_ value: String) { self.stringValue = value }
    init?(stringValue: String) { self.stringValue = stringValue }
    init?(intValue: Int) { nil }
}

public struct LinkLastResult: Codable, Equatable, Hashable, Sendable {
    public var finishedAt: Date?, counts: CheckRunCounts
    public var reasonCode: IntegrationReasonCode?, retryAfterAt: Date?

    public var newCount: Int { get { counts.newCount } set { counts.newCount = newValue } }
    public var skippedCount: Int { get { counts.skippedCount } set { counts.skippedCount = newValue } }
    public var carriedOverCount: Int { get { counts.carriedOverCount } set { counts.carriedOverCount = newValue } }
    public var failedCount: Int { get { counts.failedCount } set { counts.failedCount = newValue } }

    enum CodingKeys: String, CodingKey {
        case finishedAt = "finished_at", reasonCode = "reason_code", errorCode = "error_code", retryAfterAt = "retry_after_at"
    }

    public init(newCount: Int = 0, skippedCount: Int = 0, carriedOverCount: Int = 0, failedCount: Int = 0) {
        counts = CheckRunCounts(newCount: newCount, skippedCount: skippedCount, carriedOverCount: carriedOverCount, failedCount: failedCount)
    }

    public init(from decoder: any Decoder) throws {
        counts = try CheckRunCounts(from: decoder)
        let c = try decoder.container(keyedBy: CodingKeys.self)
        finishedAt = try c.decodeIfPresent(Date.self, forKey: .finishedAt)
        reasonCode = try c.decodeIfPresent(IntegrationReasonCode.self, forKey: .reasonCode)
            ?? c.decodeIfPresent(IntegrationReasonCode.self, forKey: .errorCode)
        retryAfterAt = try c.decodeIfPresent(Date.self, forKey: .retryAfterAt)
    }

    public func encode(to encoder: any Encoder) throws {
        try counts.encode(to: encoder)
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encodeIfPresent(finishedAt, forKey: .finishedAt)
        try c.encodeIfPresent(reasonCode, forKey: .reasonCode)
        try c.encodeIfPresent(retryAfterAt, forKey: .retryAfterAt)
    }
}

/// Wire `LinkSummary` (`checklist-api-integrations/src/types.rs`).
public struct IntegrationLink: Decodable, Equatable, Hashable, Identifiable, Sendable {
    public var id: String, revision: Int64 = 1, connectionID: String, projectID: String, providerID: String
    public var host = "", externalScope: String, scopeDisplay: String, scopeURL: String?
    public var visibility: ExternalVisibility = .private, epicMode: EpicMode = .createOnFirstItem
    public var epicID: String?, epicName: String?, epicNameTemplate: String?
    public var startMode: StartMode = .allOpen, startModeLocked = false
    public var writeBack = LinkWriteBackConfig(), activityNotesEnabled = true, perRunCap = 25
    public var state: LinkState = .active, healthState: LinkHealthState = .healthy
    public var lastErrorCode: IntegrationReasonCode?, lastResult: LinkLastResult?, pendingActionCount = 0

    enum CodingKeys: String, CodingKey {
        case id, revision, host, visibility, state
        case connectionID = "connection_id", projectID = "project_id", providerID = "provider_id"
        case externalScope = "external_scope", scopeDisplay = "scope_display", scopeURL = "scope_url"
        case epicMode = "epic_mode", epicID = "epic_id", epicName = "epic_name", epicNameTemplate = "epic_name_template"
        case startMode = "start_mode", startModeLocked = "start_mode_locked"
        case writeBackConfig = "write_back_config", writeBackLegacy = "write_back"
        case activityNotesEnabled = "activity_notes_enabled", perRunCap = "per_run_cap"
        case healthState = "health_state", lastErrorCode = "last_error_code"
        case lastRunSummary = "last_run_summary", lastResultLegacy = "last_result"
        case pendingActionCount = "pending_action_count"
    }

    public init(id: String, connectionID: String, projectID: String, providerID: String, scope: String) {
        self.id = id; self.connectionID = connectionID; self.projectID = projectID
        self.providerID = providerID; self.externalScope = scope; self.scopeDisplay = scope
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id); connectionID = try c.decode(String.self, forKey: .connectionID)
        projectID = try c.decode(String.self, forKey: .projectID); providerID = try c.decode(String.self, forKey: .providerID)
        revision = try c.decodeIfPresent(Int64.self, forKey: .revision) ?? 1
        host = c.str(.host); externalScope = c.str(.externalScope)
        scopeDisplay = c.str(.scopeDisplay, default: externalScope)
        scopeURL = try c.decodeIfPresent(String.self, forKey: .scopeURL)
        visibility = try c.decodeIfPresent(ExternalVisibility.self, forKey: .visibility) ?? .unknown
        epicMode = try c.decodeIfPresent(EpicMode.self, forKey: .epicMode) ?? .createOnFirstItem
        epicID = try c.decodeIfPresent(String.self, forKey: .epicID)
        epicName = try c.decodeIfPresent(String.self, forKey: .epicName)
        epicNameTemplate = try c.decodeIfPresent(String.self, forKey: .epicNameTemplate)
        startMode = try c.decodeIfPresent(StartMode.self, forKey: .startMode) ?? .allOpen
        startModeLocked = c.bool(.startModeLocked)
        writeBack = try c.decodeIfPresent(LinkWriteBackConfig.self, forKey: .writeBackConfig)
            ?? c.decodeIfPresent(LinkWriteBackConfig.self, forKey: .writeBackLegacy) ?? .init()
        activityNotesEnabled = c.bool(.activityNotesEnabled, default: true); perRunCap = c.int(.perRunCap, default: 25)
        state = try c.decodeIfPresent(LinkState.self, forKey: .state) ?? .active
        healthState = try c.decodeIfPresent(LinkHealthState.self, forKey: .healthState) ?? .healthy
        lastErrorCode = try c.decodeIfPresent(IntegrationReasonCode.self, forKey: .lastErrorCode)
        lastResult = try c.decodeIfPresent(LinkLastResult.self, forKey: .lastRunSummary)
            ?? c.decodeIfPresent(LinkLastResult.self, forKey: .lastResultLegacy)
        pendingActionCount = c.int(.pendingActionCount)
    }
}
