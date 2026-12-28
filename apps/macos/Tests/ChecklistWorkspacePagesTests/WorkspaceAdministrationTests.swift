import ChecklistSharedWeb
@testable import ChecklistStyle
@testable import ChecklistTestFixtures
import ChecklistTransport
@testable import ChecklistWatchCore
import ChecklistWorkspaceAdminHost
import ChecklistWorkspaceMediaIntake
import ChecklistWorkspaceMediaLifecycle
@testable import ChecklistWorkspacePages
import XCTest

@MainActor
final class WorkspaceAdministrationTests: XCTestCase {
    func testTwentyOnePermittedMenuEntriesMapToTheirOwnRoundAndControl() throws {
        let states = ["draft", "open", "closed", "canceled", "archived"]
        let plans: [MediaRoundSheet: AdministrationPlan] = [
            .item: .intake(.newItem(round: "r")),
            .intake: .intake(.intake(round: "r")),
            .publication: .intake(.publish(round: "r")),
            .link: .intake(.linkTicket(round: "r", item: "i")),
            .linkItem: .intake(.linkItemTicket(round: "r", item: "i")),
            .context: .manage("r", .review_context), .bulk: .manage("r", .group_decisions),
            .cancel: .manage("r", .cancel), .close: .manage("r", .close), .archive: .manage("r", .archive),
            .delete: .manage("r", .delete), .successor: .manage("r", .successor),
            .rework: .manage("r", .rework), .send: .manage("r", .send_result),
        ]
        var count = 0
        for state in states {
            for option in MediaRoundSheet.allCases where option.permits(state) {
                let place = AdministrationPlace.round(option, "r", "i")
                XCTAssertEqual(try XCTUnwrap(AdministrationPlan(place)), plans[option], "\(state) \(option)")
                count += 1
            }
        }
        XCTAssertEqual(count, 21)
        XCTAssertNil(AdministrationPlan(.round(.group, "r", "i")))
        XCTAssertNil(AdministrationPlan(.round(.linkItem, "r", nil)))
        XCTAssertNil(AdministrationPlan(.round(.link, "", nil)))
        XCTAssertEqual(AdministrationPlan(.round(.link, "r", nil)), .intake(.linkTicket(round: "r")))
        XCTAssertEqual(AdministrationPlan(.reviewTypes), .intake(.reviewTypes))
        XCTAssertEqual(AdministrationPlan(.newRound("v")), .intake(.newRound(type: "v")))
    }

    func testEachWindowKeepsIndependentRecoveryStateForEachArea() throws {
        let suite = "checklist.test.admin.join.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let first = AdminPreferences(window: UUID(), defaults: defaults)
        let other = AdminPreferences(window: UUID(), defaults: defaults)
        let pages = [first, other].flatMap { prefs in
            AdminArea.allCases.map { ObjectIdentifier(WorkspaceAdministration.preference(for: $0, in: prefs)) }
        }
        XCTAssertEqual(Set(pages).count, AdminArea.allCases.count * 2)
        XCTAssertTrue(WorkspaceAdministration.preference(for: .intake, in: first) === first.intake)
    }

    func testStorageWithNoProjectsRequiresALoadedCatalogAndRebindsOnFirstAndLastProject() async throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        try await fixture.withSession { _ in
            let model = WatchModel()
            model.client = fixture.client
            model.status = .current
            let request = AdministrationRequest(place: .storage, client: ObjectIdentifier(fixture.client),
                                                project: nil, sheet: false, changed: {})
            model.projects = .failed(.stale)
            XCTAssertNil(AdministrationScope(watcher: model, request: request))
            model.projects = .loaded([])
            let empty = try XCTUnwrap(AdministrationScope(watcher: model, request: request))
            XCTAssertNil(empty.anchor)
            XCTAssertTrue(empty.catalog.isEmpty)
            let owner = AdministrationOwner(watcher: model, scope: empty, request: request, open: { _ in XCTFail() })
            let desk = owner.makeDesk(.storage, client: fixture.client)
            XCTAssertTrue(desk.authorized)
            XCTAssertNil(desk.projectID)
            let bound = AdministrationRequest(place: .storage, client: request.client, project: "p", sheet: false, changed: {})
            XCTAssertNil(AdministrationScope(watcher: model, request: bound))
            model.projects = .loaded([try workspaceRow()])
            XCTAssertFalse(desk.authorized)
            owner.active = false
            let scope = try XCTUnwrap(AdministrationScope(watcher: model, request: bound))
            let project = AdministrationOwner(watcher: model, scope: scope, request: bound, open: { _ in XCTFail() })
            let projectDesk = project.makeDesk(.storage, client: fixture.client)
            XCTAssertTrue(projectDesk.authorized)
            model.selectedProject = WatchID("p", "p")
            model.projects = .loaded([])
            XCTAssertFalse(projectDesk.authorized)
            XCTAssertNil(try XCTUnwrap(AdministrationScope(watcher: model, request: request)).anchor)
            model.client = nil
            XCTAssertNil(AdministrationScope(watcher: model, request: request))
        }
    }

    func testInstallationStorageRemainsUnscopedAndTheDeskExpiresOnCatalogAndGrantChanges() async throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        try await fixture.withSession { _ in
            let model = WatchModel()
            model.client = fixture.client
            model.status = .current
            model.selectedProject = WatchID("p", "p")
            let request = AdministrationRequest(place: .storage, client: ObjectIdentifier(fixture.client),
                                                project: nil, sheet: false, changed: {})
            XCTAssertNil(AdministrationScope(watcher: model, request: request))
            model.projects = .loaded([try workspaceRow(), try workspaceRow(id: "q", archived: true)])
            let scope = try XCTUnwrap(AdministrationScope(watcher: model, request: request))
            XCTAssertEqual(scope.anchor?.id, "p".opaqueID)
            XCTAssertEqual(scope.catalog.count, 2)
            let owner = AdministrationOwner(watcher: model, scope: scope, request: request, open: { _ in XCTFail() })
            let desk = owner.makeDesk(.storage, client: fixture.client)
            XCTAssertNil(desk.projectID)
            XCTAssertTrue(desk.authorized)
            model.projects = .loaded([try workspaceRow()])
            XCTAssertFalse(desk.authorized)
            model.projects = .loaded([try workspaceRow(grant: "2"), try workspaceRow(id: "q", archived: true)])
            XCTAssertFalse(desk.authorized)
            owner.active = false
            model.projects = .loaded([try workspaceRow(), try workspaceRow(id: "q", archived: true)])
            XCTAssertFalse(desk.authorized)
            XCTAssertTrue(fixture.requests("/v1/command-admissions").isEmpty)
        }
    }

    private func workspaceWithArchive(_ client: ChecklistClient) throws -> WatchModel {
        let model = WatchModel()
        model.client = client
        model.status = .current
        model.projects = .loaded([try workspaceRow(), try workspaceRow(id: "q", archived: true)])
        return model
    }

    func testTicketCleanupFromAllProjectsRequiresAnExplicitLiveTarget() async throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        try await fixture.withSession { _ in
            let client = fixture.client
            let model = try workspaceWithArchive(client)
            let request = AdministrationRequest(place: .ticketCleanup("t"), client: ObjectIdentifier(client),
                                                project: "p", sheet: true, changed: {})
            let scope = try XCTUnwrap(AdministrationScope(watcher: model, request: request))
            let owner = AdministrationOwner(watcher: model, scope: scope, request: request, open: { _ in XCTFail() })
            let desk = owner.makeDesk(try XCTUnwrap(AdministrationPlan(request.place)), client: client)
            XCTAssertEqual(desk.projectID, "p")
            XCTAssertEqual(desk.area, .storage)
            XCTAssertTrue(desk.authorized)
            XCTAssertNil(AdministrationPlan(.ticketCleanup("")))
            for project in [nil, "q", "unknown"] {
                let invalid = AdministrationRequest(place: .ticketCleanup("t"), client: ObjectIdentifier(client),
                                                    project: project, sheet: true, changed: {})
                XCTAssertNil(AdministrationScope(watcher: model, request: invalid))
            }
            model.selectedProject = WatchID("q", "q")
            XCTAssertFalse(desk.authorized)
            XCTAssertNil(AdministrationScope(watcher: model, request: request))
        }
    }

    func testProjectDesksCannotSwitchProjectsClientsOrArchivedPrivileges() async throws {
        let fixture = try OwnerFixture { _, _, _ in false }
        try await fixture.withSession { _ in
            let client = fixture.client
            let model = try workspaceWithArchive(client)
            model.selectedProject = WatchID("p", "p")
            let routes: [(AdministrationPlace, AdminArea)] = [
                (.settings, .settings), (.requirements, .settings), (.storage, .storage), (.reviewTypes, .intake), (.round(.context, "r", nil), .rounds),
            ]
            var desks: [any AdminDesk] = []
            for (place, area) in routes {
                let request = AdministrationRequest(place: place, client: ObjectIdentifier(client), project: "p", sheet: false, changed: {})
                let scope = try XCTUnwrap(AdministrationScope(watcher: model, request: request))
                let owner = AdministrationOwner(watcher: model, scope: scope, request: request, open: { _ in XCTFail() })
                let desk = owner.makeDesk(try XCTUnwrap(AdministrationPlan(place)), client: client)
                XCTAssertEqual(desk.projectID, "p")
                XCTAssertEqual(desk.area, area)
                XCTAssertTrue(desk.authorized)
                desks.append(desk)
            }
            model.selectedProject = WatchID("q", "q")
            XCTAssertTrue(desks.allSatisfy { !$0.authorized })
            let archived = AdministrationRequest(place: .reviewTypes, client: ObjectIdentifier(client), project: "q", sheet: false, changed: {})
            XCTAssertNil(AdministrationScope(watcher: model, request: archived))
            model.selectedProject = WatchID("p", "p")
            model.client = nil
            XCTAssertTrue(desks.allSatisfy { !$0.authorized })
        }
    }
}
