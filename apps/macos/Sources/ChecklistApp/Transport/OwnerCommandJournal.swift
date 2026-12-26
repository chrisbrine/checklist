import Foundation

struct Admission: Codable {
    let command_id: String
    let command_admission: String?

    func validate() throws {
        guard command_id.isWireUUID, command_id.dropFirst(14).first == "4",
              let command_admission, command_admission.isOpaqueHeader, command_admission.utf8.count <= 512 else {
            throw ClientError.invalidResponse
        }
    }
}

struct Journal: Codable {
    enum MediaDecisionReceipt: String, Codable {
        case awaitingLookup, committed, succeeded
    }

    struct Command: Codable {
        let admission: Admission
        let intent: OwnerIntent
        var feature: CommandFeature? = nil
        var settled: Bool? = nil
        var decisionReceipt: MediaDecisionReceipt? = nil

        var isLinkedMediaDecision: Bool { feature != nil && intent.method == "media_decide" }
        var hasTerminalReceipt: Bool { settled == true || decisionReceipt == .committed || decisionReceipt == .succeeded }
    }

    struct Draft: Codable {
        let target: DraftScope
        let content: Data
    }

    var commands: [Command] = []
    var drafts: [Draft] = []
}

public struct CommandFeature: Codable, Equatable, Sendable {
    public let scope: DraftScope
    public let content: Data?

    public init(scope: DraftScope, content: Data? = nil) {
        self.scope = scope
        self.content = content
    }
}

extension ChecklistClient {
    private func journalAccount(_ scope: InstallationScope) -> String {
        let fields = [scope.origin.description, scope.serverID, scope.incarnation, scope.authorityEpoch, scope.issuer, scope.issuerGeneration]
        return "journal:" + Data(fields.joined(separator: "\n").utf8).sha256
    }

    func journal(_ scope: InstallationScope) throws -> Journal {
        guard let data = try storage.read(journalAccount(scope)) else { return Journal() }
        return try JSONDecoder().decode(Journal.self, from: data)
    }

    func save(_ journal: Journal, scope: InstallationScope) throws {
        let data = try JSONEncoder().encode(journal)
        guard journal.commands.filter({ $0.settled != true }).count <= 16,
              journal.drafts.count <= 32, data.count <= 512 * 1024 else {
            throw ClientError.journalFull
        }
        try storage.write(data, to: journalAccount(scope))
        let capacity = DraftCapacity.record(journal, scope: scope, bytes: data.count)
        NotificationCenter.default.post(name: DraftCapacity.changed, object: capacity)
    }

    public func saveDraft(_ content: Data, target: DraftScope) throws {
        try updateDraft(target) { _ in content }
    }

    package func updateDraft(_ target: DraftScope, _ transform: @Sendable (Data?) throws -> Data?) throws {
        try checkJournalTarget(target)
        guard let scope = binding?.scope, (1...512).contains(target.form.utf8.count) else {
            throw ClientError.pairingRequired
        }
        var value = try journal(scope)
        let updated = try transform(value.drafts.first { $0.target == target }?.content)
        value.drafts.removeAll { $0.target == target }
        if let updated { value.drafts.append(.init(target: target, content: updated)) }
        try save(value, scope: scope)
    }

    public func draft(for target: DraftScope) throws -> Data? {
        try checkJournalTarget(target)
        guard let scope = binding?.scope else { throw ClientError.pairingRequired }
        return try journal(scope).drafts.first { $0.target == target }?.content
    }
}

/// Only byte counts cross actors. Include the journal's JSON string escaping and
/// base64 overhead so the very first edit that exceeds a limit is marked unsaved.
package final class DraftCapacity: @unchecked Sendable {
    private struct Totals {
        let bytes: Int
        let entries: [DraftScope: Int]
        let pending: Int
        var commands = 0
    }
    private struct Slot { weak var capacity: DraftCapacity? }
    private final class Registry: @unchecked Sendable {
        private var slots: [InstallationScope: Slot] = [:]
        private let lock = NSLock()

        func meter(_ scope: InstallationScope) -> DraftCapacity {
            lock.withLock {
                if let existing = slots[scope]?.capacity { return existing }
                slots = slots.filter { $0.value.capacity != nil }
                let capacity = DraftCapacity()
                slots[scope] = Slot(capacity: capacity)
                return capacity
            }
        }
    }

    private static let registry = Registry()
    private let lock = NSLock()
    private var totals = Totals(bytes: 0, entries: [:], pending: 0)
    package static let changed = Notification.Name("ChecklistDraftCapacityChanged")
    package var room: Int { lock.withLock { 512 * 1024 - totals.bytes } }
    package var targets: [DraftScope] { lock.withLock { Array(totals.entries.keys) } }
    package var pending: Int { lock.withLock { totals.pending } }

    @discardableResult static func record(_ journal: Journal, scope: InstallationScope, bytes: Int) -> DraftCapacity {
        let meter = registry.meter(scope)
        let encoder = JSONEncoder()
        var entries: [DraftScope: Int] = [:]
        for item in journal.drafts { entries[item.target] = try? encoder.encode(item).count }
        let pending = journal.commands.filter { $0.settled != true }.count
        meter.lock.withLock { meter.totals = Totals(bytes: bytes, entries: entries, pending: pending, commands: journal.commands.count) }
        return meter
    }

    package func canAdmit(_ intent: OwnerIntent, feature: CommandFeature) -> Bool {
        let snapshot = lock.withLock { totals }
        let admission = Admission(command_id: UUID().uuidString, command_admission: String(repeating: "x", count: 512))
        let command = Journal.Command(admission: admission, intent: intent, feature: feature)
        guard let size = try? JSONEncoder().encode(command).count else { return false }
        let comma = snapshot.commands == 0 ? 0 : 1
        return snapshot.pending < 16 && snapshot.bytes + size + comma <= 512 * 1024
    }

    package func fits(_ content: Data, at target: DraftScope) -> Bool {
        let snapshot = lock.withLock { totals }
        let old = snapshot.entries[target]
        guard old != nil || snapshot.entries.count < 32,
              let encoded = try? JSONEncoder().encode(Journal.Draft(target: target, content: content)) else { return false }
        let comma = old == nil && !snapshot.entries.isEmpty ? 1 : 0
        return snapshot.bytes - (old ?? 0) + encoded.count + comma <= 512 * 1024
    }
}

extension ChecklistClient {
    package func draftSnapshot(_ target: DraftScope, in scope: InstallationScope) throws
        -> (data: Data?, capacity: DraftCapacity) {
        try checkJournalTarget(target)
        guard binding?.scope == scope else { throw ClientError.stale }
        let value = try journal(scope)
        let meter = try DraftCapacity.record(value, scope: scope, bytes: JSONEncoder().encode(value).count)
        return (value.drafts.first { $0.target == target }?.content, meter)
    }

    package func storeDraft(_ data: Data?, at target: DraftScope, in scope: InstallationScope) throws {
        guard binding?.scope == scope else { throw ClientError.stale }
        try updateDraft(target) { _ in data }
    }

    package func savedRequestData(in scope: InstallationScope) throws -> [(OpaqueID, Data)] {
        guard binding?.scope == scope else { throw ClientError.stale }
        return try journal(scope).drafts.compactMap { item in
            guard let project = item.target.projectID, item.target.form.hasPrefix("request:"),
                  (try? checkJournalTarget(item.target)) != nil else { return nil }
            return (project.opaqueID, item.content)
        }
    }

    package func answerAbsent(_ id: String, at target: DraftScope) async throws -> Bool {
        guard let scope = binding?.scope, let item = try featureCommand(for: target),
              id.opaqueID == item.id.opaqueID, !commandFlights.contains(id.opaqueID) else { throw ClientError.stale }
        let reply = try await fetchCommandReply(id, fenceAuth: true)
        try checkJournalTarget(target)
        return binding?.scope == scope && reply.isAuthoritativeCommandAbsence && !commandFlights.contains(id.opaqueID)
    }

    package func earlierRequestCommands(_ request: OpaqueID, excluding target: DraftScope) throws -> [(String, CommandFeature)] {
        try checkJournalTarget(target)
        guard let scope = binding?.scope else { throw ClientError.stale }
        return try journal(scope).commands.compactMap { command in
            guard let feature = command.feature, feature.scope.projectID.opaqueID == target.projectID.opaqueID,
                  feature.scope != target, feature.scope.form.hasPrefix("request:"),
                  let body = try? JSONDecoder().decode(WatchValue.self, from: command.intent.arguments),
                  body["request_id"].string.opaqueID == request else { return nil }
            return (command.admission.command_id, feature)
        }
    }

    package func checkRoom(_ intent: OwnerIntent, feature: CommandFeature, in scope: InstallationScope) throws {
        try checkJournalTarget(feature.scope)
        guard binding?.scope == scope else { throw ClientError.stale }
        var value = try journal(scope)
        let reserved = Admission(command_id: UUID().uuidString, command_admission: String(repeating: "x", count: 512))
        value.commands.append(.init(admission: reserved, intent: intent, feature: feature))
        guard value.commands.filter({ $0.settled != true }).count <= 16,
              try JSONEncoder().encode(value).count <= 512 * 1024 else { throw ClientError.journalFull }
    }
}
