import ChecklistTransport

struct AgentIssuerRead {
    let reads: any LegacyAgentReads
    let selection: AgentSelection
    let generation: String?

    func issuer(_ computer: AgentRosterComputer) async throws -> String {
        if let legacy = computer.legacyIssuer {
            let machines = try await computers()
            guard machines.contains(where: { $0.identity == legacy.opaqueID && $0.label == computer.label }),
                  try await containsSession(on: legacy) else { throw WatchIssue.changed }
            return legacy
        }
        var matches: [String] = []
        for machine in try await computers() where machine.id != "unknown" {
            if try await containsSession(on: machine.id) { matches.append(machine.id) }
        }
        guard matches.count == 1, let issuer = matches.first else { throw WatchIssue.changed }
        return issuer
    }

    private func computers() async throws -> [AgentComputer] {
        let machines = try await allAgentRows { cursor in
            try await reads.computers(project: selection.projectID, cursor: cursor, generation: generation)
        }
        try ensureDistinctAgents(machines.map(\.identity))
        return machines
    }

    private func containsSession(on machine: String) async throws -> Bool {
        let sessions = try await allAgentRows { cursor in
            try await reads.sessions(machine: machine, project: selection.projectID, includeEnded: false,
                                     cursor: cursor, generation: generation)
        }
        try ensureDistinctAgents(sessions.map(\.identity))
        return sessions.contains { $0.identity == selection.session.identity && $0.state == "current" }
    }
}
