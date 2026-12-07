import ChecklistTransport
import Foundation

struct ConversationReadiness: Sendable {
    enum Capability: String {
        case binding = "desktop_host_binding"
        case observation = "current_host_readiness"

        var detail: String {
            switch self {
            case .binding: "This session has no qualified desktop delivery binding."
            case .observation: "No current host readiness observation."
            }
        }
    }

    struct Observation: Sendable {
        let message: String
        let delivery: String
        let status: String
        let observedAt: Date

        init(_ row: WatchValue) throws {
            message = try row.requiredText("message_id")
            delivery = try row.requiredText("delivery_id")
            status = try row.requiredText("status")
            let date = try row.requiredText("observed_at")
            observedAt = try Date.ISO8601FormatStyle(includingFractionalSeconds: date.contains(".")).parse(date)
        }
    }

    let missing: Capability
    let observation: Observation?
    let proof: String?

    init(_ data: WatchValue, address: ConversationAddress, provider: String) throws {
        guard address.matches(data), data["provider"].string == provider,
              let capability = data["missing_capability"].string.flatMap(Capability.init(rawValue:)),
              data["readiness"].string == (capability == .binding ? "unavailable" : "unknown")
        else { throw ClientError.invalidResponse }
        missing = capability
        proof = data["proof_level"].string
        let prior = data["last_host_observation"]
        observation = prior == .null ? nil : try Observation(prior)
        if capability == .binding, observation != nil { throw ClientError.invalidResponse }
    }

    static func read(_ address: ConversationAddress, provider: String, using client: ChecklistClient) async throws -> Self? {
        let scope = try await client.currentProjectScope(address.ticket.project)
        do {
            let data = try await client.ownerQuery("delivery_host_status", project: address.ticket.project,
                                                   fields: address.readArguments)
            guard try await client.currentProjectScope(address.ticket.project) == scope else { throw ClientError.stale }
            return try Self(data, address: address, provider: provider)
        } catch let error as ClientError where error.isUnavailableProjection {
            return nil
        }
    }
}
