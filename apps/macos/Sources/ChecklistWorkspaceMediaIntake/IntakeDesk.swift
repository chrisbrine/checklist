import ChecklistMedia
import ChecklistTransport
import ChecklistWorkspaceAdminHost
import Foundation

@MainActor
package final class IntakeDesk: AdminDesk {
    package let area = AdminArea.intake
    package let projectID: String?
    let api: MediaClient
    let destination: IntakeDestination
    let changed: @MainActor () -> Void
    private let access: @MainActor () -> Bool
    private var scope: InstallationScope?
    private var busy = false
    private(set) var current: IntakeVisit?
    var dialogs = IntakeDialogs()
    package var openRetainedRound: (@MainActor (String) -> Void)?

    package init(client: ChecklistClient, project: String, authorized: @escaping @MainActor () -> Bool,
                 changed: @escaping @MainActor () -> Void, destination: IntakeDestination = .reviewTypes) {
        self.projectID = project
        self.api = MediaClient(client: client, project: project)
        self.access = authorized
        self.changed = changed
        self.destination = destination
    }

    package var authorized: Bool { !api.project.isEmpty && access() }

    package func read() async throws -> AdminSnapshot {
        try await execute(open: true) { try await $0.read(self.destination) }
    }

    package func draft(_ name: String, values: [String: String]) async throws -> AdminSnapshot {
        try await execute { try await $0.draft(name, values) }
    }

    package func propose(_ name: String) async throws -> AdminSnapshot {
        try await execute { try await $0.propose(name) }
    }

    package func end() {
        current = nil
        dialogs.dismiss()
    }

    private func execute(open: Bool = false, _ work: (IntakeVisit) async throws -> AdminSnapshot) async throws -> AdminSnapshot {
        guard !busy else { throw ClientError.stale }
        busy = true
        defer { busy = false }
        guard authorized else { end(); throw ClientError.revoked }
        if open, current == nil { current = IntakeVisit(self) }
        guard let visit = current else { throw ClientError.stale }
        do {
            let live = try await api.client.currentProjectScope(api.project)
            guard scope == nil || live == scope else { throw ClientError.revoked }
            scope = live
            visit.scope = live
            try visit.active()
            let answer = try await work(visit)
            try await visit.validate()
            return answer
        } catch { return try await failure(error, visit: visit) }
    }

    private func failure(_ error: any Error, visit: IntakeVisit) async throws -> AdminSnapshot {
        guard visit === current, authorized, !Task.isCancelled, WatchIssue(error) != .denied,
              (try? await api.client.currentProjectScope(api.project)) == scope, scope != nil else {
            end()
            throw error
        }
        try visit.active()
        return try await visit.refuse(error)
    }
}

@MainActor
final class IntakeVisit {
    weak var owner: IntakeDesk?
    let api: MediaClient
    var state = IntakeState()
    var controls: IntakeControls?
    var scope: InstallationScope?
    var uploads: [URL: MediaIntakeUpload] = [:]
    var pending: IntakePending?
    var pendingID: String?
    var interrupted: [DraftScope: String] = [:]
    var requiresRefresh = false
    var feature: DraftScope { DraftScope(projectID: api.project, form: "shared-media-intake-v1") }
    var journal: AdminJournal<IntakePending> { AdminJournal(client: api.client, scope: feature) }

    func draftJournal(for scope: DraftScope) -> AdminJournal<Data> {
        AdminJournal(bytes: api.client, scope: scope)
    }

    init(_ owner: IntakeDesk) {
        self.owner = owner
        api = owner.api
    }

    func active() throws {
        try Task.checkCancellation()
        guard let owner, owner.current === self, owner.authorized else { throw ClientError.revoked }
    }

    func validate() async throws {
        try active()
        guard try await api.client.currentProjectScope(api.project) == scope else { throw ClientError.revoked }
        try active()
    }

    func read(_ destination: IntakeDestination) async throws -> AdminSnapshot {
        if try await hasPending(includeUploads: true) { return try waiting() }
        if controls == nil || requiresRefresh || state.section == .receipt {
            try await open(destination)
        } else if state.section == .home {
            try await home(type: state.type["id"].string, round: state.round["id"].string)
        } else {
            try await IntakeCheck(state).verify(api)
            if state.section == .plan { try await restore() }
        }
        return try show()
    }

    func show(_ status: AdminStatus = .ready, _ message: String = "", saving: Bool = false) throws -> AdminSnapshot {
        try active()
        let next = IntakeControls(state, previous: controls, saving: saving)
        let snapshot = try AdminSnapshot(display: next.display, drafts: next.drafts, proposals: next.actions,
                                         status: status, message: message)
        controls = next
        return snapshot
    }

    func refuse(_ error: any Error) async throws -> AdminSnapshot {
        if try await hasPending(includeUploads: true) { return try waiting("The result is still unconfirmed. Check the receipt before continuing.") }
        try await validate()
        if error is IntakeMappingConflict, state.section == .plan {
            try await restore()
            return try show(.stale, "Another window changed this row. Check its slot and group before continuing.")
        }
        if (error as? IntakeProblem)?.message == IntakeFile.changed.message {
            state.files = []
            uploads = [:]
        }
        if let problem = error as? IntakeProblem, controls != nil { return try show(.refused, problem.message) }
        if case ClientError.refused(409, _) = error, controls != nil {
            return try show(.refused, "Check the selected rows, their slots and groups, then try again.")
        }
        requiresRefresh = true
        state = IntakeState()
        uploads = [:]
        controls = nil
        let display = IntakeDisplay(section: "home", summary: "Refresh to reload Media setup.")
        return try AdminSnapshot(display: display, proposals: ["refresh"], status: .stale,
                                 message: (error as? IntakeProblem)?.message ?? WatchIssue(error).title)
    }
}
