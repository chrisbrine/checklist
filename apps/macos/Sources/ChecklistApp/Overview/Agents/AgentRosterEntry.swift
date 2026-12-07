import Foundation

package struct AgentRosterEntry: Identifiable, Sendable {
    package let agent: AgentRosterAgent
    package let computer: AgentRosterComputer
    package let project: AgentProjectIdentity

    package var id: AgentRosterRowID { .init(project.id, agent.session.id) }
    package var selection: AgentSelection { .init(project: project, computer: computer, agent: agent) }

    package static func ordered(_ projects: [AgentRosterProject]) -> [Self] {
        projects.flatMap { group in
            group.computers.flatMap { computer in
                computer.agents.map { Self(agent: $0, computer: computer, project: group.project) }
            }
        }.sorted(by: precedes)
    }

    private static func precedes(_ lhs: Self, _ rhs: Self) -> Bool {
        for (left, right) in [(lhs.computer.label, rhs.computer.label), (lhs.project.name, rhs.project.name),
                              (lhs.agent.session.label, rhs.agent.session.label)] {
            let order = left.localizedStandardCompare(right)
            if order != .orderedSame { return order == .orderedAscending }
        }
        for (left, right) in [(lhs.computer.id, rhs.computer.id), (lhs.project.id, rhs.project.id),
                              (lhs.agent.session.id, rhs.agent.session.id)] where !left.utf8.elementsEqual(right.utf8) {
            return left.utf8.lexicographicallyPrecedes(right.utf8)
        }
        return false
    }
}
