import ChecklistTestFixtures
import AppKit
import ChecklistOwner
@testable import ChecklistTransport
import ChecklistWatchCore
import Foundation
import os
import XCTest
@testable import ChecklistConnection
@testable import ChecklistEvidence
@testable import ChecklistMedia
@testable import ChecklistSharedWeb
@testable import ChecklistStyle
@testable import ChecklistTicketActions
@testable import ChecklistWorkspaceWindow
@MainActor
final class WorkspaceWindowTests: XCTestCase {
    func testWindowsShareOneClientAndKeepIndependentNavigationWithoutListingReads() async throws {
        let fixture = try WatchFixture { request, reply, _ in WindowNetwork.reply(request, reply) }
        defer { fixture.server.close() }
        let primary = WatchModel()
        let secondary = WatchModel(windowID: UUID())
        let peers = WatchWorkspacePeers(primary: primary)
        let watch = try await fixture.start(primary)
        defer { watch.cancel() }
        peers.register(secondary)
        XCTAssertEqual(secondary.projects.value?.map(\.id.id), ["p", "q", "old"])

        var search = WatchQuery()
        search.text = "overlap"
        primary.setQuery(search)
        secondary.setQuery(search)
        XCTAssertTrue(primary.client === secondary.client)
        XCTAssertEqual(fixture.streams.values.count, 1)
        XCTAssertFalse(fixture.server.requests.contains { $0.path.contains("/tickets") || $0.path.contains("/epics") })

        secondary.selectProject(WatchID("p", "p"))
        XCTAssertEqual(secondary.selectedProject, WatchID("p", "p"))
        XCTAssertNil(primary.selectedProject)
        XCTAssertEqual(primary.query.text, "overlap")
    }

    func testGrantRevocationConcealsBothWindowsBeforeReplacementRead() async throws {
        let deferRead = Record<Bool>()
        let held = Record<LoopbackHTTPS.Reply>()
        let fixture = try WatchFixture { request, reply, _ in
            if request.path == "/v1/projects", !deferRead.values.isEmpty {
                held.add(reply)
                return true
            }
            return WindowNetwork.reply(request, reply)
        }
        defer { fixture.server.close() }
        let primary = WatchModel()
        let secondary = WatchModel(windowID: UUID())
        let peers = WatchWorkspacePeers(primary: primary)
        let watch = try await fixture.start(primary)
        defer { watch.cancel() }
        peers.register(secondary)

        let ticket = WatchDestination.ticket(.init("p", "p-ticket"))
        for watcher in [primary, secondary] { watcher.open(ticket) }
        let prior = secondary.invalidationID
        deferRead.add(true)
        let stream = try XCTUnwrap(fixture.streams.values.first)
        let revoke = ActivityFrame.change("revoke-p", cursor: "revoked", project: "p",
                                          entity: .init(id: nil, kind: "grant"), kind: "grant_revoked")
        stream.write(revoke + ActivityFrame.checkpoint("revoked"))
        try await waitForWatch { !held.values.isEmpty }
        for watcher in [primary, secondary] {
            XCTAssertNil(watcher.navigation.current)
            XCTAssertFalse(watcher.projects.value?.contains(where: { $0.id.project == "p" }) ?? true)
        }
        XCTAssertNotEqual(prior, secondary.invalidationID)
        WatchFixture.projects(try XCTUnwrap(held.values.first))
        try await waitForWatch { held.values.count == 2 }
        WatchFixture.projects(try XCTUnwrap(held.values.last))
        try await waitForWatch {
            primary.projects.value?.map(\.id.project) == ["q", "old"]
                && secondary.projects.value?.map(\.id.project) == ["q", "old"]
        }
    }

    func testReopenUsesSavedIdentityAndRejectsOtherInstallationOrMissingGrant() async throws {
        let fixture = try WatchFixture { request, reply, _ in WindowNetwork.reply(request, reply) }
        defer { fixture.server.close() }
        let primaryDefaults = WindowMemoryDefaults()
        let secondaryDefaults = WindowMemoryDefaults()
        let uuid = UUID()
        let registry = WorkspaceWindowRegistry(defaults: primaryDefaults) {
            $0 == uuid ? secondaryDefaults : WindowMemoryDefaults()
        }
        let watch = try await fixture.start(registry.primary.watcher)
        defer { watch.cancel() }
        let window = registry.window(uuid)
        registry.attach(window)
        await window.restoreNavigation()
        let ticket = WatchID("p", "p-ticket")
        window.openTicket(ticket)
        window.watcher.setPanel(.attachments)
        window.saveNavigation()
        let snapshot = window.navigation
        registry.detach(window)

        XCTAssertEqual(registry.lastWorkspaceID, uuid)
        XCTAssertNil(registry.primary.watcher.navigation.current)
        let reopened = registry.window(registry.lastWorkspaceID)
        registry.attach(reopened)
        await reopened.restoreNavigation()
        XCTAssertEqual(reopened.windowID, uuid)
        XCTAssertEqual(reopened.watcher.navigation.current?.destination, .ticket(ticket))
        XCTAssertEqual(reopened.watcher.navigation.current?.panel, .attachments)
        XCTAssertEqual(reopened.watcher.selectedProject, WatchID("p", "p"))

        let scope = try await fixture.client.currentScope()
        try assertScopeFence(snapshot, exact: scope, registry: registry)
    }

    func testFocusObserverUsesOnlyItsAttachedNativeWindow() async throws {
        _ = NSApplication.shared
        let window = offscreenWindow()
        let other = offscreenWindow()
        defer { window.close(); other.close() }
        var activations = 0
        let observer = WorkspaceWindowFocusView { activations += 1 }
        window.contentView = observer
        let initial = activations

        NotificationCenter.default.post(name: NSWindow.didBecomeKeyNotification, object: other)
        XCTAssertEqual(activations, initial)
        NotificationCenter.default.post(name: NSWindow.didBecomeKeyNotification, object: window)
        XCTAssertEqual(activations, initial + 1)
        window.contentView = nil
        NotificationCenter.default.post(name: NSWindow.didBecomeKeyNotification, object: window)
        XCTAssertEqual(activations, initial + 1)
    }

    private func offscreenWindow() -> NSWindow {
        let window = NSWindow(contentRect: .init(x: 0, y: 0, width: 400, height: 300),
                              styleMask: [.titled], backing: .buffered, defer: true)
        window.isReleasedWhenClosed = false
        return window
    }

    private func assertScopeFence(_ navigation: WorkspaceWindowNavigation, exact scope: InstallationScope,
                                  registry: WorkspaceWindowRegistry) throws {
        let data = try JSONEncoder().encode(WorkspaceWindowSnapshot(installation: scope, navigation: navigation))
        let replacement = InstallationScope(origin: scope.origin, serverID: scope.serverID, incarnation: "later",
                                            authorityEpoch: scope.authorityEpoch, issuer: scope.issuer,
                                            issuerGeneration: scope.issuerGeneration)
        XCTAssertNil(WorkspaceWindowSnapshot.read(data, installation: replacement))
        let restored = try XCTUnwrap(WorkspaceWindowSnapshot.read(data, installation: scope))
        let cleanWatcher = registry.window(UUID()).watcher
        let other = try XCTUnwrap(registry.primary.watcher.projects.value?.first(where: { $0.id.project == "q" }))
        XCTAssertEqual(restored.restore(cleanWatcher, visibleProjects: [other]), .tickets)
        XCTAssertNil(cleanWatcher.selectedProject)
        XCTAssertNil(cleanWatcher.navigation.current)
    }
}

private enum WindowNetwork {
    static func reply(_ request: LoopbackHTTPS.Request, _ reply: LoopbackHTTPS.Reply) -> Bool {
        guard request.path == "/v1/projects" else { return false }
        WatchFixture.projects(reply)
        return true
    }
}

private final class WindowMemoryDefaults: UserDefaults {
    private let values = OSAllocatedUnfairLock(initialState: [String: Data]())

    override func set(_ value: Any?, forKey key: String) {
        let data = (value as? Data) ?? (value as? String).map { Data($0.utf8) }
        values.withLock { $0[key] = data }
    }

    override func data(forKey key: String) -> Data? { values.withLock { $0[key] } }

    override func string(forKey key: String) -> String? {
        data(forKey: key).flatMap { String(data: $0, encoding: .utf8) }
    }
}
