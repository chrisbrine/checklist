import ChecklistTransport
import CryptoKit
import Foundation

public struct DeliveryAlertAddress: Codable, Hashable, Sendable {
    public let project: OpaqueID
    public let ticket: OpaqueID
    public let message: OpaqueID
    public let delivery: OpaqueID
    public let generation: OpaqueID

    init?(event: ResourceInvalidation) {
        guard let address = event.delivery, event.entityKind == "delivery",
              event.projectID.opaqueID == address.project_id, event.entityID.opaqueID == address.delivery_id else { return nil }
        self.init(project: address.project_id, ticket: address.task_id, message: address.message_id,
                  delivery: address.delivery_id, generation: address.recipient_authorization_generation)
    }

    init?(project: OpaqueID, ticket: OpaqueID, message: OpaqueID, delivery: OpaqueID, generation: OpaqueID) {
        let scope = [project, ticket, message, delivery]
        let raw = generation.rawValue
        guard scope.allSatisfy({ !$0.rawValue.isEmpty }), let value = Int64(raw), value > 0,
              String(value) == raw else { return nil }
        self.project = project
        self.ticket = ticket
        self.message = message
        self.delivery = delivery
        self.generation = generation
    }

    var note: StorageLink { .note(project: project.rawValue, ticket: ticket.rawValue, id: message.rawValue) }

    func signal(_ state: String) -> DesktopAlertSignal? {
        guard ["unavailable", "failed", "uncertain", "held_for_approval"].contains(state) else { return nil }
        let id = [ticket, message, delivery, generation].map { "\($0.rawValue.utf8.count):\($0.rawValue)" }.joined()
        return DesktopAlertSignal(id: id, project: project.rawValue, revision: state, kind: .deliveryIssue, target: .delivery(self))
    }
}

struct DesktopDeliveryLedger {
    private var rows: [DeliveryAlertAddress: DesktopAlertSignal] = [:]
    private(set) var hasExactEvents = false

    var signals: [DesktopAlertSignal] { Array(rows.values) }

    mutating func apply(_ changes: [ResourceInvalidation]) {
        for change in changes {
            guard let address = DeliveryAlertAddress(event: change), let state = change.delivery?.issue_state else { continue }
            if let signal = address.signal(state) {
                hasExactEvents = true
                rows[address] = signal
            } else if state == "clear" {
                hasExactEvents = true
                rows[address] = nil
            }
        }
    }

    mutating func replace(_ note: StorageLink, legacy: [DesktopAlertSignal]) {
        guard !hasExactEvents else { return }
        rows = rows.filter { $0.key.note != note }
        for signal in legacy {
            if case let .delivery(address) = signal.target { rows[address] = signal }
        }
    }

    mutating func revoke(project: OpaqueID) {
        rows = rows.filter { $0.key.project != project }
    }
}

extension InstallationScope {
    var alertKey: String {
        let values = [origin.description, serverID, incarnation, authorityEpoch, issuer, issuerGeneration]
        let bytes = Data(values.map { "\($0.utf8.count):\($0)" }.joined().utf8)
        return SHA256.hash(data: bytes).description
    }
}
