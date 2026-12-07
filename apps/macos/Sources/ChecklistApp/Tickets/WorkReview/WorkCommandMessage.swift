import ChecklistOwner
import ChecklistTransport
import ChecklistWatchCore
import Foundation

enum WorkCommandMessage {
    static func refusal(_ receipt: CommandReceipt, command: WorkReviewTransactions.Command) throws -> String? {
        guard receipt.terminal, ["rejected", "failed"].contains(receipt.outcome),
              ["work_recover", "work_claim_recover"].contains(command.method) else { return nil }
        let reply = try JSONDecoder().decode(WatchValue.self, from: receipt.body)
        let error = reply["error"]
        let details = error["details"]
        if error["code"].string == "STALE_CLAIM", let current = details.identifier("current_attempt_id") {
            return "The claim changed. Current attempt: " + current
        }
        guard command.method == "work_recover", let attempt = command.attempt,
              details["attempt_id"].string.opaqueID == attempt.opaqueID else { return nil }
        return closureRefusal(error, details: details)
    }

    private static func closureRefusal(_ error: WatchValue, details: WatchValue) -> String? {
        switch (error["code"].string, details["state"].string) {
        case ("NATIVE_CLOSURE_UNPROVEN", "unknown"):
            switch details["missing_capability"].string {
            case "native_conversation_binding":
                return "Closure is unknown. This attempt has no verified native conversation binding."
            case "host_process_and_registry_closure":
                return "Closure is unknown. The host has not proved that both the process and registry entry are gone."
            default: return nil
            }
        case ("NATIVE_CLOSURE_PENDING", "release_pending"):
            guard details.identifier("observation_ref") != nil else { return nil }
            let blocker = details.identifier("blocked_on")?.workLabel.lowercased() ?? "recorded work"
            return "The host proved closure. Release is waiting on " + blocker + "."
        default: return nil
        }
    }

    static func closure(_ reply: WatchValue, ticket: WatchID, attempt: String?) throws -> String {
        guard let attempt, reply["attempt_id"].string.opaqueID == attempt.opaqueID, reply["state"].string == "released",
              let reference = reply.identifier("observation_ref"), reply["task"]["id"].string.opaqueID == ticket.id.opaqueID,
              reply["task"]["project_id"].string.opaqueID == ticket.project.opaqueID,
              reply["task"]["active_attempt_id"].string.opaqueID != attempt.opaqueID else { throw ClientError.invalidResponse }
        return "The host released this claim. Closure receipt: " + reference
    }

    static func release(_ reply: WatchValue, ticket: WatchID) throws -> String {
        guard reply["id"].string.opaqueID == ticket.id.opaqueID,
              reply["project_id"].string.opaqueID == ticket.project.opaqueID, reply["active_attempt_id"] == .null,
              let category = reply["status_category"].string, ["queued", "review"].contains(category)
        else { throw ClientError.invalidResponse }
        return "Claim released."
    }

    static func policy(_ reply: WatchValue, ticket: WatchID, command: WorkReviewTransactions.Command) throws -> String {
        let task = reply["task"]
        let attempt = reply["attempt"]
        guard let target = command.attempt, let version = command.policyRevision,
              task["id"].string.opaqueID == ticket.id.opaqueID, task["project_id"].string.opaqueID == ticket.project.opaqueID,
              task["active_attempt_id"].string.opaqueID == target.opaqueID, task["pending_policy_revision"] == .null,
              OwnerTicketContext.contains(attempt, on: ticket), attempt["id"].string.opaqueID == target.opaqueID,
              attempt["state"].string == "active", attempt["policy_revision"].integer == version
        else { throw ClientError.invalidResponse }
        return "Review rules acknowledged."
    }
}
