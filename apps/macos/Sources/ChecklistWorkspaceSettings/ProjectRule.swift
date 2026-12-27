import ChecklistEvidence
import ChecklistTransport
import ChecklistWatchCore
import Foundation

package enum AgentRule: String, Sendable {
    case allowed, ownerOnly = "owner_only"

    package init?(_ settings: WatchValue) {
        guard let value = settings["policy"]["agent_rule_changes"].string else { return nil }
        self.init(rawValue: value)
    }

    package func save(_ client: ChecklistClient, project: WatchID, observed: WatchValue) async throws {
        guard observed["id"].string.opaqueID == project.id.opaqueID, let revision = observed["revision"].integer, revision > 0,
              let previous = Self(observed) else { throw ClientError.invalidResponse }
        let scope = try await client.currentScope()
        _ = try await sendWatchCommand(client, method: "project_settings_save", project: project.project, form: project.id,
                                       fields: ["expected_revision": .integer(revision),
                                                "policy": .object(["agent_rule_changes": .string(rawValue)])]) {
            let fresh = try await client.watchRead(["v1", "projects", project.project, "settings"], project: project.project)
            guard try await client.currentScope() == scope, fresh["id"].string.opaqueID == project.id.opaqueID,
                  fresh["revision"].integer == revision, Self(fresh) == previous else { throw WatchIssue.changed }
        }
    }
}
