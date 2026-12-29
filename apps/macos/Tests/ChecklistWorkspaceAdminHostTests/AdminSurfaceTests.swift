import Foundation
import ChecklistTransport
import XCTest
@testable import ChecklistSharedWeb
@testable import ChecklistWorkspaceAdminHost

@MainActor
final class AdminSurfaceTests: XCTestCase {
    let project = PageProject(id: "p", name: "Project")
    let view = UUID()

    private func request(_ kind: String, area: String = "settings", _ fields: [String: String] = [:]) -> PageRequest {
        let args = ["area": area, "schema": "1"].merging(fields) { _, field in field }
        return PageRequest(kind: kind, fields: args, view: view, number: 1)
    }

    private func refused(_ page: AdminSurface, _ request: PageRequest) async {
        do { _ = try await page.perform(request); XCTFail("Unexpected delivery") } catch {}
    }

    private func read(_ page: AdminSurface) async throws -> String {
        let reply = try await page.perform(request("admin_read", area: page.desk.area.rawValue))
        return try XCTUnwrap(reply["snapshot"])
    }

    func testRegistryUsesOnlyOneAreaAndRotatesTheDisplayedVersion() async throws {
        let cases = try AdminCase.load()
        XCTAssertEqual(cases.map(\.area), AdminArea.allCases.map(\.rawValue))
        for item in cases {
            let desk = try FixtureDesk(item)
            let registry = AdminRegistry.page(desk: desk, project: project)
            XCTAssertNotNil(registry.page(item.area))
            XCTAssertNil(registry.page("media"))
            let page = AdminSurface(desk: desk, project: project)
            XCTAssertTrue(page.routes.isEmpty)
            XCTAssertFalse(page.accepts(PageAddress("/v1/projects/p")))
            XCTAssertEqual(page.start, ["surface": "administration", "area": item.area])
            XCTAssertEqual(page.requests["admin_propose"]?.press, true)
            let initial = try await read(page)
            let draft = request("admin_draft", area: item.area, [
                "snapshot": initial, "control": item.draft, "values": #"{"\#(item.field)":"Games"}"#,
            ])
            let saved = try await page.perform(draft)
            let version = try XCTUnwrap(saved["snapshot"])
            XCTAssertNotEqual(initial, version)
            XCTAssertEqual(desk.title, "Games")
            await refused(page, draft)
            let proposal = request("admin_propose", area: item.area, ["snapshot": version, "control": item.proposal])
            let receipt = try await page.perform(proposal)
            XCTAssertTrue(receipt["payload"]?.contains("recorded") == true)
            await refused(page, proposal)
            XCTAssertEqual(desk.saves, 1)
            XCTAssertEqual(desk.proposals, 1)
            page.end()
        }
    }

    func testClosedRequestFieldsAndReplayAtTheDesktopBoundary() throws {
        let desk = try FixtureDesk(AdminCase.load()[0])
        let page = AdminSurface(desk: desk, project: project)
        let fields = ["operation": "admin_read", "schema": "1", "area": "settings",
                      "view": view.uuidString, "version": "1", "number": "5"]
        func decode(_ message: [String: String], after: Int = 4) throws -> DesktopRequest {
            try DesktopRequest(message, view: view.uuidString, after: after, rules: page.requests)
        }
        XCTAssertNoThrow(try decode(fields))
        XCTAssertThrowsError(try decode(fields, after: 5))
        for (key, value) in ["method": "write", "path": "/v1", "command": "mutate", "area": "too_long_name",
                             "version": "2", "view": UUID().uuidString, "operation": "admin_delete"] {
            var changed = fields
            changed[key] = value
            XCTAssertThrowsError(try decode(changed))
        }
    }

    func testAnEmptyCatalogAllowsOnlyAuthorizedInstallationStorage() async throws {
        for item in try AdminCase.load() {
            let desk = try FixtureDesk(item)
            XCTAssertFalse(AdminSurface.canOpen(desk, project: nil))
            desk.projectID = nil
            XCTAssertEqual(AdminSurface.canOpen(desk, project: nil), desk.area == .storage)
            guard desk.area == .storage else { continue }
            let page = AdminSurface(desk: desk, project: nil)
            XCTAssertTrue(page.installationOnly)
            XCTAssertTrue(page.projects.isEmpty)
            XCTAssertTrue(page.routes.isEmpty)
            _ = try await read(page)
            desk.beforeReply = { [weak desk] in desk?.authorized = false }
            await refused(page, request("admin_read", area: "storage"))
            XCTAssertEqual(desk.ends, 1)
            XCTAssertFalse(AdminSurface.canOpen(desk, project: nil))
        }
    }

    func testDeskAndWindowScopeMustMatchAtEntryAndAfterAwait() async throws {
        let desk = try FixtureDesk(AdminCase.load()[0])
        desk.projectID = nil
        XCTAssertFalse(AdminSurface.canOpen(desk, project: project))
        desk.projectID = "other"
        let other = AdminSurface(desk: desk, project: project)
        await refused(other, request("admin_read"))
        XCTAssertEqual(desk.reads, 0)
        desk.projectID = "p"
        let page = AdminSurface(desk: desk, project: project)
        await refused(page, request("admin_read", area: "rounds"))
        await refused(page, request("admin_read", ["schema": "2"]))
        XCTAssertEqual(desk.reads, 0)
        desk.beforeReply = { [weak desk] in desk?.authorized = false }
        await refused(page, request("admin_read"))
        desk.authorized = true
        await refused(page, request("admin_read"))
        XCTAssertEqual(desk.reads, 1)
        page.end()
        XCTAssertEqual(desk.ends, 2)
        let installation = try FixtureDesk(AdminCase.load()[1])
        installation.projectID = nil
        XCTAssertTrue(AdminSurface.canOpen(installation, project: project))
        let storage = AdminSurface(desk: installation, project: project)
        installation.projectID = project.id
        await refused(storage, request("admin_read", area: "storage"))
        XCTAssertEqual(installation.reads, 0)
    }

    func testReentrantProposalAndLateReceiptCannotReplaceLiveData() async throws {
        let desk = try FixtureDesk(AdminCase.load()[0])
        let page = AdminSurface(desk: desk, project: project)
        let first = try await read(page)
        page.changed()
        await refused(page, request("admin_propose", ["snapshot": first, "control": desk.item.proposal]))
        let second = try await read(page)
        await refused(page, request("admin_propose", ["snapshot": second, "control": "not_offered"]))
        let third = try await read(page)
        let proposal = request("admin_propose", ["snapshot": third, "control": desk.item.proposal])
        desk.beforeReply = {
            await self.refused(page, proposal)
            await self.refused(page, self.request("admin_read"))
            page.changed()
        }
        await refused(page, proposal)
        desk.beforeReply = {}
        XCTAssertEqual(desk.proposals, 1)
        page.scope(to: [])
        await refused(page, request("admin_read"))
        XCTAssertEqual(desk.ends, 1)
    }

    func testBoundedDisplayAndExactUTF8Drafts() throws {
        for key in ["command_id", "credentials", "path", "filePath", "route", "signature", "signed_url", "token"] {
            XCTAssertThrowsError(try AdminSnapshot(display: ["outer": [[key: "private"]]]))
            XCTAssertThrowsError(try AdminSnapshot(display: ["ok": true], drafts: ["edit": [key: 10]]))
        }
        for draft in [#"{"name":"🌲🌲"}"#, #"{"name":true}"#, #"{"name":"a","name":"b"}"#,
                      #"{"name":"a","extra":""}"#, #"{"name":"/x"}"#, #"{"name":"~/x"}"#, #"{"name":"file:x"}"#] {
            XCTAssertThrowsError(try AdminFields.decode(draft, limits: ["name": 4]))
        }
        XCTAssertThrowsError(try AdminSnapshot(display: ["title": String(repeating: "x", count: 262_144)]))
        XCTAssertThrowsError(try AdminSnapshot(display: ["ok": true], proposals: ["same", "same"]))
        XCTAssertThrowsError(try AdminSnapshot(display: ["ok": true], proposals: ["bad/name"]))
        XCTAssertThrowsError(try AdminSnapshot(display: ["ok": true], drafts: ["edit": ["field": 32_769]]))
        XCTAssertThrowsError(try AdminSnapshot(display: ["ok": true], message: String(repeating: "x", count: 1_025)))
        XCTAssertThrowsError(try AdminSnapshot(display: ["not an object"]))
    }

    func testUpgradeDiscardsBothOldPageChoicesForEveryAdminArea() throws {
        let key = UUID().uuidString
        let defaults = try XCTUnwrap(UserDefaults(suiteName: key))
        defer { defaults.removePersistentDomain(forName: key) }
        for shared in [false, true] {
            let keys = AdminArea.allCases.map { "workspace.page.admin_\($0.rawValue).primary.shared" }
            for key in keys { defaults.set(shared, forKey: key) }
            let prefs = AdminPreferences(window: nil, defaults: defaults)
            XCTAssertTrue(keys.allSatisfy { defaults.object(forKey: $0) == nil })
            let choices = [prefs.settings, prefs.storage, prefs.intake, prefs.rounds]
            XCTAssertEqual(Set(choices.map(ObjectIdentifier.init)).count, 4)
        }
    }

    func testAccessibleProposalNeedsMacConsentAndCurrentScope() async throws {
        let desk = try FixtureDesk(AdminCase.load()[0])
        let page = AdminSurface(desk: desk, project: project)
        let first = try await read(page)
        let proposal = request("admin_propose", ["snapshot": first, "control": desk.item.proposal])
        let consent = Consent()
        page.consent = consent
        let cancelled = await offered(proposal, on: page)
        XCTAssertEqual(cancelled, ["offered": "native"])
        await refused(page, proposal)
        XCTAssertEqual(desk.proposals, 0)

        let next = try await read(page)
        let action = request("admin_propose", ["snapshot": next, "control": desk.item.proposal])
        consent.answer = { name in XCTAssertEqual(name, desk.item.proposal); return true }
        let result = await offered(action, on: page)
        XCTAssertTrue(result?["payload"]?.contains("recorded") == true)
        await refused(page, action)
        let final = try await read(page)
        let stale = request("admin_propose", ["snapshot": final, "control": desk.item.proposal])
        consent.answer = { [weak page] _ in page?.changed(); return true }
        let response = await offered(stale, on: page)
        XCTAssertNil(response)
        XCTAssertTrue(consent.cancelled)
        XCTAssertEqual(desk.proposals, 1)
    }

    func testInstallationStorageReceivesSSEEventsForNonAnchorProjects() throws {
        let cases = try AdminCase.load()
        let storageDesk = try FixtureDesk(cases[1])
        storageDesk.projectID = nil
        let anchored = AdminSurface(desk: storageDesk, project: project)
        let unanchored = AdminSurface(desk: storageDesk, project: nil)
        let foreignChange = PageChange(kind: "backup_completed", family: "backup", project: PageID("other"))
        XCTAssertEqual(anchored.classes(of: foreignChange), ["administration"])
        XCTAssertEqual(unanchored.classes(of: foreignChange), ["administration"])
        XCTAssertTrue(anchored.observesAllProjects)
        XCTAssertTrue(unanchored.observesAllProjects)
        // Stream relays non-anchor storage event as reset without leaking foreign project ID.
        let stream = DesktopStream(scope: PageScope([project]), observesAllProjects: anchored.observesAllProjects) {
            anchored.classes(of: $0)
        }
        var frames: [Wire] = []
        stream.send = { frames.append($0) }
        try stream.subscribe(after: "view_0")
        let raw = Data(#"{"event_id":"e1","project_id":"other","entity_kind":"backup","entity_id":"b1","kind":"backup_completed"}"#.utf8)
        stream.receive([try JSONDecoder().decode(ResourceInvalidation.self, from: raw)], reset: false)
        XCTAssertEqual(frames.last?["type"] as? String, "reset")
        XCTAssertFalse(String(describing: frames).contains("other"))
        // Project-bound storage and settings still ignore foreign projects.
        let projectStorageDesk = try FixtureDesk(cases[1])
        projectStorageDesk.projectID = "p"
        let projectStorage = AdminSurface(desk: projectStorageDesk, project: project)
        XCTAssertFalse(projectStorage.observesAllProjects)
        XCTAssertEqual(projectStorage.classes(of: foreignChange), [])
        let settingsDesk = try FixtureDesk(cases[0])
        let settings = AdminSurface(desk: settingsDesk, project: project)
        XCTAssertEqual(settings.classes(of: foreignChange), [])
    }

    private func offered(_ request: PageRequest, on page: AdminSurface) async -> [String: String]? {
        await withCheckedContinuation { continuation in
            page.offer(request) { continuation.resume(returning: $0) }
        }
    }
}

@MainActor
private final class Consent: AdminConsent {
    var answer: (String) -> Bool = { _ in false }
    var cancelled = false

    func ask(_ name: String, title: String, target: String) -> Bool {
        XCTAssertEqual(title, "Project Settings")
        XCTAssertEqual(target, "Project")
        return answer(name)
    }

    func cancel() { cancelled = true }
}
