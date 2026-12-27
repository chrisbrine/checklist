import Foundation

public struct IntegrationScopeEntry: Codable, Equatable, Hashable, Identifiable, Sendable {
    public var id: String { "\(host)::\(canonicalID)" }
    public var canonicalID: String, displayName: String, visibility: ExternalVisibility = .private
    public var host = "", linkedProjectID: String?, linkedProjectName: String?
    enum CodingKeys: String, CodingKey {
        case visibility, host, canonicalID = "canonical_id", displayName = "display_name"
        case linkedProjectID = "linked_project_id", linkedProjectName = "linked_project_name"
    }
    public init(canonicalID: String, displayName: String, visibility: ExternalVisibility = .private) {
        self.canonicalID = canonicalID; self.displayName = displayName; self.visibility = visibility
    }
    public var isAlreadyLinked: Bool { linkedProjectID != nil || linkedProjectName != nil }
}

/// Decodes server `ScopeSuggestion` (`canonical_id`, `display_name`, `reason`, `remote_name`)
/// plus optional `connection_id` / `project_id` / `project_name` (§A #5).
public struct IntegrationSuggestion: Codable, Equatable, Hashable, Identifiable, Sendable {
    public var id: String { "\(connectionID ?? "")::\(scopeCanonicalID)::\(projectID ?? "")" }
    public var scopeCanonicalID: String, scopeDisplay: String, reason: String
    public var remoteName: String?, connectionID: String?, providerID: String?
    public var projectID: String?, projectName: String?, visibility: ExternalVisibility = .unknown
    public var linkedProjectID: String?, linkedProjectName: String?

    enum CodingKeys: String, CodingKey {
        case reason, visibility, canonicalID = "canonical_id", scopeCanonicalID = "scope_canonical_id"
        case displayName = "display_name", scopeDisplay = "scope_display", remoteName = "remote_name"
        case connectionID = "connection_id", providerID = "provider_id"
        case projectID = "project_id", projectName = "project_name"
        case linkedProjectID = "linked_project_id", linkedProjectName = "linked_project_name"
    }

    public var isAlreadyLinked: Bool { linkedProjectID != nil || linkedProjectName != nil }

    public init(scope: String, reason: String, connectionID: String? = nil, projectID: String? = nil, projectName: String? = nil) {
        self.scopeCanonicalID = scope; self.scopeDisplay = scope; self.reason = reason
        self.connectionID = connectionID; self.projectID = projectID; self.projectName = projectName
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        scopeCanonicalID = try c.decodeIfPresent(String.self, forKey: .canonicalID)
            ?? c.decode(String.self, forKey: .scopeCanonicalID)
        scopeDisplay = try c.decodeIfPresent(String.self, forKey: .displayName)
            ?? c.decodeIfPresent(String.self, forKey: .scopeDisplay) ?? scopeCanonicalID
        reason = c.str(.reason); remoteName = try c.decodeIfPresent(String.self, forKey: .remoteName)
        projectID = try c.decodeIfPresent(String.self, forKey: .projectID)
        projectName = try c.decodeIfPresent(String.self, forKey: .projectName)
        connectionID = try c.decodeIfPresent(String.self, forKey: .connectionID)
        providerID = try c.decodeIfPresent(String.self, forKey: .providerID)
        visibility = try c.decodeIfPresent(ExternalVisibility.self, forKey: .visibility) ?? .unknown
        linkedProjectID = try c.decodeIfPresent(String.self, forKey: .linkedProjectID)
        linkedProjectName = try c.decodeIfPresent(String.self, forKey: .linkedProjectName)
    }

    public func encode(to encoder: any Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(scopeCanonicalID, forKey: .canonicalID); try c.encode(scopeDisplay, forKey: .displayName)
        try c.encode(reason, forKey: .reason); try c.encodeIfPresent(remoteName, forKey: .remoteName)
        try c.encodeIfPresent(connectionID, forKey: .connectionID); try c.encodeIfPresent(providerID, forKey: .providerID)
        try c.encodeIfPresent(projectID, forKey: .projectID); try c.encodeIfPresent(projectName, forKey: .projectName)
        try c.encode(visibility, forKey: .visibility)
        try c.encodeIfPresent(linkedProjectID, forKey: .linkedProjectID)
        try c.encodeIfPresent(linkedProjectName, forKey: .linkedProjectName)
    }
}

public struct IntegrationScopesPage: Codable, Equatable, Hashable, Sendable {
    public var scopes: [IntegrationScopeEntry] = [], suggestions: [IntegrationSuggestion] = []
    public var nextCursor: String?, hasMore = false, connectionID: String?, providerID: String?

    enum CodingKeys: String, CodingKey {
        case scopes, suggestions, nextCursor = "next_cursor", hasMore = "has_more"
        case connectionID = "connection_id", providerID = "provider_id"
    }

    public init(scopes: [IntegrationScopeEntry] = [], suggestions: [IntegrationSuggestion] = [], nextCursor: String? = nil) {
        self.scopes = scopes; self.suggestions = suggestions; self.nextCursor = nextCursor
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        scopes = try c.decodeIfPresent([IntegrationScopeEntry].self, forKey: .scopes) ?? []
        suggestions = try c.decodeIfPresent([IntegrationSuggestion].self, forKey: .suggestions) ?? []
        nextCursor = try c.decodeIfPresent(String.self, forKey: .nextCursor); hasMore = c.bool(.hasMore)
        connectionID = try c.decodeIfPresent(String.self, forKey: .connectionID)
        providerID = try c.decodeIfPresent(String.self, forKey: .providerID)
    }
}

public struct IntegrationLinkPreview: Codable, Equatable, Hashable, Sendable {
    public var matchingCount: Int, isLowerBound = false, alreadyImported = 0, perRunCap = 25
    enum CodingKeys: String, CodingKey {
        case matchingCount = "matching_count", isLowerBound = "is_lower_bound"
        case alreadyImported = "already_imported", perRunCap = "per_run_cap"
    }
    public init(matchingCount: Int, isLowerBound: Bool = false, alreadyImported: Int = 0, perRunCap: Int = 25) {
        self.matchingCount = matchingCount; self.isLowerBound = isLowerBound
        self.alreadyImported = alreadyImported; self.perRunCap = perRunCap
    }
}

public struct SaveIntegrationSettingsResponse: Codable, Equatable, Hashable, Sendable {
    public var intervalHours: Int?, settingsRevision: Int64
    enum CodingKeys: String, CodingKey { case intervalHours = "integration_check_interval_hours", settingsRevision = "settings_revision" }
    public init(intervalHours: Int?, settingsRevision: Int64) { self.intervalHours = intervalHours; self.settingsRevision = settingsRevision }
}

public struct IntegrationCheckStartResponse: Codable, Equatable, Hashable, Sendable {
    public var operationID: String, runID: String, joined: Bool
    enum CodingKeys: String, CodingKey { case operationID = "operation_id", runID = "run_id", joined }
    public init(operationID: String, runID: String, joined: Bool) { self.operationID = operationID; self.runID = runID; self.joined = joined }
}

public struct IntegrationEpicSummary: Codable, Equatable, Hashable, Identifiable, Sendable {
    public var id: String, name: String
    public init(id: String, name: String) { self.id = id; self.name = name }
}

public struct IntegrationProjectSummary: Codable, Equatable, Hashable, Identifiable, Sendable {
    public var id: String, name: String, archived = false, epics: [IntegrationEpicSummary] = []
    public init(id: String, name: String, archived: Bool = false, epics: [IntegrationEpicSummary] = []) {
        self.id = id; self.name = name; self.archived = archived; self.epics = epics
    }
}

public struct IntegrationsOverviewPayload: Decodable, Equatable, Hashable, Sendable {
    public var connections: [IntegrationConnection] = [], links: [IntegrationLink] = []
    enum CodingKeys: String, CodingKey { case connections, links }
    public init(connections: [IntegrationConnection] = [], links: [IntegrationLink] = []) {
        self.connections = connections; self.links = links
    }
    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        connections = try c.decodeIfPresent([IntegrationConnection].self, forKey: .connections) ?? []
        links = try c.decodeIfPresent([IntegrationLink].self, forKey: .links) ?? []
    }
}
