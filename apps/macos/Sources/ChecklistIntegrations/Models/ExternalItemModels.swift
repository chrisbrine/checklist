import Foundation

public enum ProjectedExternalState: String, Codable, Equatable, Hashable, Sendable {
    case open, closed, unknown
    public init(from decoder: any Decoder) throws {
        switch try decoder.singleValueContainer().decode(String.self) {
        case "open": self = .open
        case "closed", "resolved", "ignored": self = .closed
        default: self = .unknown
        }
    }
}

public enum ExternalItemRelation: String, Codable, Equatable, Hashable, Sendable {
    case imported, linked
    public init(from decoder: any Decoder) throws {
        self = Self(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .linked
    }
}

public struct ExternalItemCounts: Codable, Equatable, Hashable, Sendable {
    public var events: Int?, users: Int?, lastSeenAt: Date?, comments: Int?, reactions: Int?
    enum CodingKeys: String, CodingKey { case events, users, comments, reactions, lastSeenAt = "last_seen_at" }
    public init(events: Int? = nil, users: Int? = nil, lastSeenAt: Date? = nil) {
        self.events = events; self.users = users; self.lastSeenAt = lastSeenAt
    }
}

public struct ExternalItemPlannedActions: Codable, Equatable, Hashable, Sendable {
    public var onDoneText: String, onCancelText: String
    enum CodingKeys: String, CodingKey { case onDoneText = "on_done_text", onCancelText = "on_cancel_text" }
    public init(onDoneText: String, onCancelText: String) { self.onDoneText = onDoneText; self.onCancelText = onCancelText }
}

public enum ActionReceiptState: String, Codable, Equatable, Hashable, Sendable {
    case pending, applied, skipped, failed
    public init(from decoder: any Decoder) throws {
        self = Self(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .pending
    }
}

public struct ExternalActionReceipt: Codable, Equatable, Hashable, Sendable {
    public var state: ActionReceiptState, appliedVia: String?, text: String, at: Date
    public var externalActionID: String?, reasonCode: IntegrationReasonCode?
    enum CodingKeys: String, CodingKey {
        case state, text, at, appliedVia = "applied_via", externalActionID = "external_action_id", reasonCode = "reason_code"
    }
    public init(state: ActionReceiptState, text: String, at: Date, reasonCode: IntegrationReasonCode? = nil) {
        self.state = state; self.text = text; self.at = at; self.reasonCode = reasonCode
    }
}

/// Ticket detail external item projection (`docs/external-integrations.md` §1.5).
public struct ExternalItemRef: Decodable, Equatable, Hashable, Identifiable, Sendable {
    public var id: String { "\(providerID)::\(externalKey)" }
    public var providerID: String, providerName: String, category: ProviderCategory
    public var externalKey: String, shortRef: String, url: String
    public var relation: ExternalItemRelation = .imported, normalizedState: ProjectedExternalState = .open
    public var stateLabel = "Open", observedAt: Date, visibility: ExternalVisibility = .private
    public var counts: ExternalItemCounts?, planned: ExternalItemPlannedActions?
    public var lastReceipt: ExternalActionReceipt?, latestActivitySummary: String?, allowedHost: String?

    enum CodingKeys: String, CodingKey {
        case category, url, relation, visibility, counts, planned, host
        case providerID = "provider_id", providerName = "provider_name"
        case externalKey = "external_key", shortRef = "short_ref"
        case normalizedState = "normalized_state", stateLabel = "state_label"
        case observedAt = "observed_at", lastReceipt = "last_receipt"
        case latestActivitySummary = "latest_activity_summary", allowedHost = "allowed_host"
    }

    public init(providerID: String, providerName: String, category: ProviderCategory, externalKey: String, url: String) {
        self.providerID = providerID; self.providerName = providerName; self.category = category
        self.externalKey = externalKey; self.shortRef = externalKey; self.url = url; self.observedAt = Date()
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        providerID = try c.decode(String.self, forKey: .providerID); providerName = try c.decode(String.self, forKey: .providerName)
        category = try c.decodeIfPresent(ProviderCategory.self, forKey: .category) ?? .other
        externalKey = try c.decode(String.self, forKey: .externalKey); shortRef = c.str(.shortRef, default: externalKey)
        url = try c.decode(String.self, forKey: .url)
        relation = try c.decodeIfPresent(ExternalItemRelation.self, forKey: .relation) ?? .imported
        normalizedState = try c.decodeIfPresent(ProjectedExternalState.self, forKey: .normalizedState) ?? .unknown
        stateLabel = c.str(.stateLabel, default: "Unknown"); observedAt = try c.decode(Date.self, forKey: .observedAt)
        visibility = try c.decodeIfPresent(ExternalVisibility.self, forKey: .visibility) ?? .unknown
        counts = try c.decodeIfPresent(ExternalItemCounts.self, forKey: .counts)
        planned = try c.decodeIfPresent(ExternalItemPlannedActions.self, forKey: .planned)
        lastReceipt = try c.decodeIfPresent(ExternalActionReceipt.self, forKey: .lastReceipt)
        latestActivitySummary = try c.decodeIfPresent(String.self, forKey: .latestActivitySummary)
        allowedHost = try c.decodeIfPresent(String.self, forKey: .host) ?? c.decodeIfPresent(String.self, forKey: .allowedHost)
    }

    public var validatedURL: URL? { HostAllowlistValidator.validatedExternalItemURL(url, allowedHost: allowedHost) }

    public func validatedURL(manifest: IntegrationProviderManifest?) -> URL? {
        HostAllowlistValidator.validatedExternalItemURL(url, manifest: manifest, allowedHost: allowedHost)
    }

    public var hasFailedReceipt: Bool { lastReceipt?.state == .failed }
}

/// Compact source projection rendered in a ticket list row metadata line (§1.3, §4, §7.3).
public struct TicketSourceSummary: Codable, Equatable, Hashable, Sendable {
    public var providerID: String?, providerName: String, category: ProviderCategory
    public var shortRef: String, externalKey: String, stateLabel: String
    public var observedAt: Date?, moreCount = 0, updateFailed = false

    enum CodingKeys: String, CodingKey {
        case category, providerID = "provider_id", providerName = "provider_name", shortRef = "short_ref"
        case externalKey = "external_key", stateLabel = "state_label", observedAt = "observed_at"
        case moreCount = "more_count", updateFailed = "update_failed"
    }

    public init(providerName: String, category: ProviderCategory, shortRef: String, externalKey: String, stateLabel: String) {
        self.providerName = providerName; self.category = category; self.shortRef = shortRef
        self.externalKey = externalKey; self.stateLabel = stateLabel
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        providerID = try c.decodeIfPresent(String.self, forKey: .providerID)
        providerName = try c.decode(String.self, forKey: .providerName)
        category = try c.decodeIfPresent(ProviderCategory.self, forKey: .category) ?? .other
        shortRef = try c.decode(String.self, forKey: .shortRef)
        externalKey = c.str(.externalKey, default: shortRef)
        stateLabel = c.str(.stateLabel, default: "Unknown")
        observedAt = try c.decodeIfPresent(Date.self, forKey: .observedAt)
        moreCount = c.int(.moreCount); updateFailed = c.bool(.updateFailed)
    }
}

public struct SourcesFacetEntry: Codable, Equatable, Hashable, Identifiable, Sendable {
    public var id: String, name: String, count: Int
    public init(id: String, name: String, count: Int) { self.id = id; self.name = name; self.count = count }
}

public struct SourcesFacet: Codable, Equatable, Hashable, Sendable {
    public var entries: [SourcesFacetEntry]
    public init(entries: [SourcesFacetEntry] = []) { self.entries = entries }
    public var isEmpty: Bool { entries.isEmpty }
}

public enum ExternalStateFilter: String, Codable, Equatable, Hashable, Sendable, CaseIterable {
    case open, closed, updateFailed = "update_failed"
    public var label: String {
        switch self { case .open: "Open"; case .closed: "Closed"; case .updateFailed: "Update failed" }
    }
}

public struct ExternalItemDetailResponse: Decodable, Equatable, Hashable, Sendable {
    public var item: ExternalItemRef, title: String?, snapshotAttachmentID: String?
    enum CodingKeys: String, CodingKey { case item, title, snapshotAttachmentID = "snapshot_attachment_id" }
    public init(item: ExternalItemRef, title: String? = nil, snapshotAttachmentID: String? = nil) {
        self.item = item; self.title = title; self.snapshotAttachmentID = snapshotAttachmentID
    }
}
