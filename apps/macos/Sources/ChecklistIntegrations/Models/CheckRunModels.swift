import Foundation

public enum CheckRunScopeKind: String, Codable, Equatable, Hashable, Sendable {
    case global, project
    public init(from decoder: any Decoder) throws {
        self = Self(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .global
    }
}

public enum CheckRunTrigger: String, Codable, Equatable, Hashable, Sendable {
    case schedule, agent, owner, webhookNudge = "webhook_nudge"
    public init(from decoder: any Decoder) throws {
        self = Self(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .owner
    }
}

public enum CheckRunState: String, Codable, Equatable, Hashable, Sendable {
    case queued, waiting, running, succeeded, failed, finished
    public var isActive: Bool { self == .queued || self == .waiting || self == .running }
    public init(from decoder: any Decoder) throws {
        self = Self(rawValue: try decoder.singleValueContainer().decode(String.self)) ?? .finished
    }
}

public enum CheckRunWaitReason: Equatable, Hashable, Sendable, Codable {
    case backupCapture, writeAdmissionClosed, quiescence, unknown(String)
    public var rawValue: String {
        switch self {
        case .backupCapture: "backup_capture"; case .writeAdmissionClosed: "write_admission_closed"
        case .quiescence: "quiescence"; case .unknown(let value): value
        }
    }
    public init(from decoder: any Decoder) throws {
        switch try decoder.singleValueContainer().decode(String.self) {
        case "backup_capture": self = .backupCapture
        case "write_admission_closed": self = .writeAdmissionClosed
        case "quiescence": self = .quiescence
        case let raw: self = .unknown(raw)
        }
    }
    public func encode(to encoder: any Encoder) throws {
        var c = encoder.singleValueContainer(); try c.encode(rawValue)
    }
}

public struct CheckRunCounts: Codable, Equatable, Hashable, Sendable {
    public var newCount = 0, skippedCount = 0, carriedOverCount = 0, failedCount = 0
    enum CodingKeys: String, CodingKey {
        case newCount = "new", skippedCount = "skipped", carriedOverCount = "carried_over", failedCount = "failed"
    }
    public init(newCount: Int = 0, skippedCount: Int = 0, carriedOverCount: Int = 0, failedCount: Int = 0) {
        self.newCount = newCount; self.skippedCount = skippedCount
        self.carriedOverCount = carriedOverCount; self.failedCount = failedCount
    }
    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        newCount = c.int(.newCount); skippedCount = c.int(.skippedCount)
        carriedOverCount = c.int(.carriedOverCount); failedCount = c.int(.failedCount)
    }
}

public struct IntegrationLinkRunResult: Codable, Equatable, Hashable, Identifiable, Sendable {
    public var id: String { linkID }
    public var linkID: String, projectID: String, providerID: String, externalScope: String
    public var newCount = 0, skippedCount = 0, carriedOverCount = 0, failedCount = 0
    public var reasonCode: IntegrationReasonCode?
    enum CodingKeys: String, CodingKey {
        case linkID = "link_id", projectID = "project_id", providerID = "provider_id"
        case externalScope = "external_scope", newCount = "new", skippedCount = "skipped"
        case carriedOverCount = "carried_over", failedCount = "failed", reasonCode = "error_code"
    }
    public init(linkID: String, projectID: String, providerID: String, externalScope: String) {
        self.linkID = linkID; self.projectID = projectID; self.providerID = providerID; self.externalScope = externalScope
    }
}

public struct IntegrationCheckRun: Codable, Equatable, Hashable, Identifiable, Sendable {
    public var id: String, scopeKind: CheckRunScopeKind = .global, projectID: String?
    public var trigger: CheckRunTrigger = .owner, state: CheckRunState, waitReason: CheckRunWaitReason?
    public var linksTotal = 0, linksDone = 0, currentScope: String?, counts = CheckRunCounts()
    public var perLinkResults: [IntegrationLinkRunResult] = [], startedAt: Date?, finishedAt: Date?

    enum CodingKeys: String, CodingKey {
        case id, trigger, state, counts
        case scopeKind = "scope_kind", projectID = "project_id", waitReason = "wait_reason"
        case linksTotal = "links_total", linksDone = "links_done", currentScope = "current_scope"
        case perLinkResults = "per_link_results", startedAt = "started_at", finishedAt = "finished_at"
    }

    public init(id: String, scopeKind: CheckRunScopeKind = .global, projectID: String? = nil, state: CheckRunState) {
        self.id = id; self.scopeKind = scopeKind; self.projectID = projectID; self.state = state
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        scopeKind = try c.decodeIfPresent(CheckRunScopeKind.self, forKey: .scopeKind) ?? .global
        projectID = try c.decodeIfPresent(String.self, forKey: .projectID)
        trigger = try c.decodeIfPresent(CheckRunTrigger.self, forKey: .trigger) ?? .owner
        state = try c.decode(CheckRunState.self, forKey: .state)
        waitReason = try c.decodeIfPresent(CheckRunWaitReason.self, forKey: .waitReason)
        linksTotal = c.int(.linksTotal); linksDone = c.int(.linksDone)
        currentScope = try c.decodeIfPresent(String.self, forKey: .currentScope)
        counts = try c.decodeIfPresent(CheckRunCounts.self, forKey: .counts) ?? .init()
        perLinkResults = try c.decodeIfPresent([IntegrationLinkRunResult].self, forKey: .perLinkResults) ?? []
        startedAt = try c.decodeIfPresent(Date.self, forKey: .startedAt)
        finishedAt = try c.decodeIfPresent(Date.self, forKey: .finishedAt)
    }

    public func covers(projectID candidate: String) -> Bool {
        state.isActive && (scopeKind == .global || projectID == candidate)
    }
}

public struct IntegrationStatusSnapshot: Codable, Equatable, Hashable, Sendable {
    public var intervalHours: Double? = 48, settingsRevision: Int64 = 1
    public var lastRun: IntegrationCheckRun?, nextRunAt: Date?, activeRun: IntegrationCheckRun?
    public var pausedRestoreCount = 0

    enum CodingKeys: String, CodingKey {
        case intervalHours = "interval_hours", settingsRevision = "settings_revision"
        case lastRun = "last_run", nextRunAt = "next_run_at"
        case activeRun = "active_run", pausedRestoreCount = "paused_restore_count"
    }

    public init(intervalHours: Double? = 48, settingsRevision: Int64 = 1, pausedRestoreCount: Int = 0) {
        self.intervalHours = intervalHours; self.settingsRevision = settingsRevision; self.pausedRestoreCount = pausedRestoreCount
    }

    public init(from decoder: any Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        intervalHours = try c.decodeIfPresent(Double.self, forKey: .intervalHours)
        settingsRevision = try c.decodeIfPresent(Int64.self, forKey: .settingsRevision) ?? 1
        lastRun = try c.decodeIfPresent(IntegrationCheckRun.self, forKey: .lastRun)
        nextRunAt = try c.decodeIfPresent(Date.self, forKey: .nextRunAt)
        activeRun = try c.decodeIfPresent(IntegrationCheckRun.self, forKey: .activeRun)
        pausedRestoreCount = c.int(.pausedRestoreCount)
    }
}
