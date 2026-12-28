import ChecklistTransport

/// A trusted computer operation always belongs to a single selected project.
package struct AgentCoverage: Sendable {
    private let project: OpaqueID
    private let generation: String?

    package init(project: String, generation: String?) {
        self.project = project.opaqueID
        self.generation = generation
    }

    package func grant(_ id: String) -> String? {
        guard project == id.opaqueID, let generation, !generation.isEmpty else { return nil }
        return generation
    }
}

package struct AgentSelection: Equatable, Sendable {
    package let project: AgentProjectIdentity
    package let computer: AgentRosterComputer
    package let agent: AgentRosterAgent

    package init(project: AgentProjectIdentity, computer: AgentRosterComputer, agent: AgentRosterAgent) {
        self.project = project
        self.computer = computer
        self.agent = agent
    }

    package var projectID: String { project.id }
    package var sessionID: String { agent.session.id }
    package var session: AgentSession { agent.session }

    package static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.project.identity == rhs.project.identity && lhs.session.identity == rhs.session.identity
    }
}
