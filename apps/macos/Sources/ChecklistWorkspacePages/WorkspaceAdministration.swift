import ChecklistPreferences
import ChecklistSharedWeb
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import ChecklistWorkspaceAdminHost
import ChecklistWorkspaceMediaIntake
import ChecklistWorkspaceMediaLifecycle
import ChecklistWorkspaceProjectAdmin
import ChecklistWorkspaceStorageAdmin
import SwiftUI

enum AdministrationPlan: Equatable {
    case settings, storage
    case intake(IntakeDestination)
    case manage(String, MediaLifecyclePlace)

    init?(_ place: AdministrationPlace) {
        switch place {
        case .settings, .requirements: self = .settings
        case .storage: self = .storage
        case .ticketCleanup(let ticket):
            guard !ticket.isEmpty else { return nil }
            self = .storage
        case .reviewTypes: self = .intake(.reviewTypes)
        case .newRound(let type): self = .intake(.newRound(type: type))
        case .round(let option, let round, let item):
            guard !round.isEmpty, let plan = Self(option, round: round, item: item) else { return nil }
            self = plan
        }
    }

    private init?(_ option: MediaRoundSheet, round: String, item: String?) {
        switch option {
        case .item: self = .intake(.newItem(round: round))
        case .link: self = .intake(.linkTicket(round: round, item: item))
        case .linkItem:
            guard let item, !item.isEmpty else { return nil }
            self = .intake(.linkItemTicket(round: round, item: item))
        case .intake: self = .intake(.intake(round: round))
        case .publication: self = .intake(.publish(round: round))
        default:
            guard let place = MediaLifecyclePlace(rawValue: option.rawValue) else { return nil }
            self = .manage(round, place)
        }
    }

    func permits(archived: Bool, project: String?) -> Bool {
        switch self {
        case .storage: project == nil || !archived
        case .settings: project != nil
        case .intake, .manage: project != nil && !archived
        }
    }
}

/// Installation Storage can open even when the loaded catalog has no project to display.
/// Its desk never inherits the visible project's authority.
struct AdministrationScope: Hashable {
    struct Project: Hashable {
        let id: OpaqueID
        let grant: OpaqueID?
        let name: String
        let archived: Bool

        init(_ row: WatchRow) {
            id = row.id.project.opaqueID
            name = row.title
            grant = row.value["grant_generation"].display.opaqueID
            archived = row.value["archived"].bool == true
        }

        var storage: StorageProject { .init(id: id.rawValue, name: name, archived: archived) }
    }

    let client: ObjectIdentifier
    let window: ObjectIdentifier
    let place: AdministrationPlace
    let anchor: Project?
    let project: OpaqueID?
    let catalog: [Project]
    let selection: WatchID?

    @MainActor private static func projects(_ watcher: WatchModel, client: ObjectIdentifier) -> [Project]? {
        guard watcher.client.map(ObjectIdentifier.init) == client, watcher.status == .current,
              let rows = watcher.projects.value else { return nil }
        let entries = rows.map(Project.init)
        guard Set(entries.map(\.id)).count == entries.count else { return nil }
        return entries
    }

    @MainActor private static func permitsSelection(_ request: AdministrationRequest, selected: WatchID?, id: OpaqueID) -> Bool {
        if case .ticketCleanup = request.place {
            return request.project != nil && (selected == nil || selected?.project.opaqueID == id)
        }
        return !request.sheet || selected?.project.opaqueID == id
    }

    @MainActor init?(watcher: WatchModel, request: AdministrationRequest) {
        guard let plan = AdministrationPlan(request.place), let entries = Self.projects(watcher, client: request.client) else { return nil }
        let target = request.project.opaqueID
        let selected = watcher.selectedProject
        if request.place == .storage, target == nil, !request.sheet {
            anchor = entries.first { $0.id == selected?.project.opaqueID } ?? entries.first
        } else {
            guard let target, let row = entries.first(where: { $0.id == target }),
                  plan.permits(archived: row.archived, project: request.project),
                  Self.permitsSelection(request, selected: selected, id: target) else { return nil }
            anchor = row
        }
        self.client = request.client
        window = ObjectIdentifier(watcher)
        place = request.place
        project = target
        selection = selected
        catalog = plan == .storage ? entries : []
    }
}

@MainActor
package enum WorkspaceAdministration {
    package static func presenter(watcher: WatchModel, preferences: AdminPreferences,
                                  events: DesktopEvents, open: @escaping @MainActor (StorageLink) -> Void,
                                  openRound: @escaping @MainActor (String, String) -> Void) -> AdministrationPresenter {
        { request in
            guard let scope = AdministrationScope(watcher: watcher, request: request),
                  let client = watcher.client, let plan = AdministrationPlan(request.place) else {
                return AnyView(ContentUnavailableView("Page unavailable", systemImage: "lock",
                    description: Text("Check your connection and project access, then reopen this page.")))
            }
            let owner = AdministrationOwner(watcher: watcher, scope: scope, request: request, open: open)
            let desk = owner.makeDesk(plan, client: client)
            (desk as? IntakeDesk)?.openRetainedRound = { round in
                guard owner.authorized(), let project = scope.project else { return }
                openRound(project.rawValue, round)
            }
            let preference = preference(for: desk.area, in: preferences)
            let project = scope.anchor.map {
                PageProject(id: $0.id.rawValue, name: $0.name, archived: $0.archived, grantGeneration: $0.grant?.rawValue)
            }
            return AnyView(AdministrationContent(mount: .init(owner, desk), project: project, preference: preference,
                host: (client, events)).id(scope))
        }
    }

    static func preference(for area: AdminArea, in prefs: AdminPreferences) -> PagePreference {
        switch area {
        case .settings: prefs.settings
        case .storage: prefs.storage
        case .intake: prefs.intake
        case .rounds: prefs.rounds
        }
    }
}

@MainActor
final class AdministrationOwner {
    let watcher: WatchModel
    let scope: AdministrationScope
    let request: AdministrationRequest
    let open: @MainActor (StorageLink) -> Void
    var active = true

    init(watcher: WatchModel, scope: AdministrationScope, request: AdministrationRequest,
         open: @escaping @MainActor (StorageLink) -> Void) {
        self.watcher = watcher
        self.scope = scope
        self.request = request
        self.open = open
    }

    func authorized() -> Bool {
        active && AdministrationScope(watcher: watcher, request: request) == scope
    }

    private func changed() {
        guard authorized() else { return }
        request.changed()
        watcher.refresh()
    }

    func makeDesk(_ plan: AdministrationPlan, client: ChecklistClient) -> any AdminDesk {
        guard let project = scope.project?.rawValue else {
            return StorageAdminDesk(client: client, projects: scope.catalog.map(\.storage), authorized: authorized, open: open)
        }
        switch plan {
        case .settings:
            return ProjectAdminDesk(client: client, projectID: project, authorized: authorized, refresh: changed,
                                    openRequirements: request.place == .requirements)
        case .storage:
            if case .ticketCleanup(let ticket) = request.place {
                let desk = StorageAdminDesk(client: client, projects: scope.catalog.map(\.storage),
                                            ticket: (project, ticket), authorized: authorized, open: open)
                desk.cleanupChanged = changed
                return desk
            }
            return StorageAdminDesk(client: client, projects: scope.catalog.map(\.storage), projectID: project,
                                    authorized: authorized, open: open)
        case .intake(let target):
            return IntakeDesk(client: client, project: project, authorized: authorized, changed: changed, destination: target)
        case .manage(let round, let place):
            let desk = MediaLifecycleDesk(client: client, project: project, round: round, authorized: authorized, changed: changed)
            desk.place = place
            return desk
        }
    }
}

private struct AdministrationContent: View {
    struct Mount {
        let owner: AdministrationOwner
        let desk: any AdminDesk
        init(_ owner: AdministrationOwner, _ desk: any AdminDesk) { self.owner = owner; self.desk = desk }
    }

    @State var mount: Mount
    let project: PageProject?
    let preference: PagePreference
    let host: (ChecklistClient, DesktopEvents)

    var body: some View {
        AdminPage(desk: mount.desk, project: project, host: host, preference: preference, consent: { AdministrationConsent() })
            .onAppear { mount.owner.active = true }
            .onDisappear { mount.owner.active = false; mount.desk.end() }
    }
}
