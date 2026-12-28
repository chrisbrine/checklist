import ChecklistOverview
import ChecklistSharedWeb
import ChecklistTransport
import ChecklistWatchCore
import ChecklistWorkspacePeople
import Foundation

/// An opaque, one-use presentation. The page cannot supply a command or an account.
package struct WorkspaceAgentSheet: Identifiable {
    package enum Destination {
        case note(AgentSession, WatchID?, [AgentMessageGroup])
        case computer(AgentComputerAction)
        case rename(WorkspaceRename)
    }

    enum Request: Equatable {
        case note(PeopleNoteTarget)
        case computer(PeopleComputerTarget)
    }

    package let id = UUID()
    let request: Request
    let access: WorkspaceAccess
    let original: WatchRow
    package let destination: Destination

    @MainActor package var current: WatchRow? {
        guard let row = try? access.row(PageID(original.id.project)), row.id == original.id,
              row.value["grant_generation"] == original.value["grant_generation"],
              row.value["archived"].bool != true else { return nil }
        return row
    }

    @MainActor package var client: ChecklistClient { access.client }
}

extension WorkspaceAccess {
    func overview(_ session: PageID, in project: PageID) async throws -> AgentSessionOverview {
        let data = try await client.ownerRead(["v1", "agents", session.text, "overview"], project: project.text,
            arguments: [.init(name: "project_id", value: project.text)])
        return try AgentSessionOverview(data, session: session.text, project: project.text)
    }

    func composer(_ target: PeopleNoteTarget) async throws -> WorkspaceAgentSheet {
        let row = try row(target.project)
        let summary = try await overview(target.session, in: target.project)
        guard summary.agent.session.label.opaqueID == target.sessionLabel.opaqueID else { throw PageRefusal() }
        let ticket = target.ticket.map { WatchID(target.project.text, $0.text) }
        if let ticket {
            let data = try await AgentTicket.read(ticket, using: client)
            guard AgentTicket.open(data["status_category"].string), data["archived"].bool != true,
                  data["trashed"].bool != true else { throw PageRefusal() }
        }
        return .init(request: .note(target), access: self, original: row,
            destination: .note(summary.agent.session, ticket, AgentMessageGroup.group(summary.received.rows)))
    }

    /// The workspace's machine ID is the issuer, not the physical host ID used for rename.
    func computer(_ target: PeopleComputerTarget) async throws -> WorkspaceAgentSheet {
        guard let reads, target.nameSource != .unknown else { throw PageRefusal() }
        let project = target.project.text, row = try row(target.project)
        let generation = row.value["grant_generation"].display
        let page = try await reads.sessions(machine: target.machine.text, project: project, includeEnded: false,
                                            cursor: nil, generation: generation)
        guard let session = page.rows.first(where: { $0.state == "current" }) else { throw PageRefusal() }
        let summary = try await overview(PageID(session.id), in: target.project)
        let selection = AgentSelection(project: summary.projects[0], computer: summary.computer, agent: summary.agent)
        guard selection.computer.label.opaqueID == target.label.opaqueID else { throw PageRefusal() }
        let coverage = AgentCoverage(project: project, generation: generation)
        let control = try await destination(target, selection: selection, coverage: coverage, reads: reads)
        return .init(request: .computer(target), access: self, original: row, destination: control)
    }

    private func destination(_ target: PeopleComputerTarget, selection: AgentSelection, coverage: AgentCoverage,
                             reads: any LegacyAgentReads) async throws -> WorkspaceAgentSheet.Destination {
        if target.action == .rename {
            let rename = try await WorkspaceRename(access: self, target: target, selection: selection)
            return .rename(rename)
        }
        var action = AgentComputerAction(reads: reads, computer: selection.computer, selection: selection,
                                       coverage: coverage, kind: target.action == .grant ? .grantFull : .revoke)
        action.expectedIssuer = target.machine.text
        _ = try await action.confirm()
        return .computer(action)
    }
}

extension WorkspaceDeskBridge {
    package func sheets() async -> Set<String> {
        guard handlers.openAgent != nil, let authority = try? checked(nil) else { return [] }
        return authority.reads == nil ? ["send_note"] : ["send_note", "grant", "rename", "revoke"]
    }

    package func revalidateWork(session: PageID, in project: PageID) async throws {
        try await check(project) { authority in
            let summary = try await authority.overview(session, in: project)
            guard !summary.agent.work.isEmpty else { throw PageRefusal() }
        }
    }

    package func revalidateNote(_ target: PeopleNoteTarget) async throws {
        prepared = nil
        prepared = try await check(target.project) { try await $0.composer(target) }
    }

    package func revalidateComputer(_ target: PeopleComputerTarget) async throws {
        prepared = nil
        prepared = try await check(target.project) { try await $0.computer(target) }
    }

    package func openComposer(_ target: PeopleNoteTarget) throws { try present(.note(target)) }
    package func openComputerControl(_ target: PeopleComputerTarget) throws { try present(.computer(target)) }

    private func present(_ request: WorkspaceAgentSheet.Request) throws {
        defer { prepared = nil }
        guard let open = handlers.openAgent, let prepared, prepared.request == request,
              let row = prepared.current, visibleProjects.contains(PageID(row.id.project)) else { throw PageRefusal() }
        try open(prepared)
    }
}
