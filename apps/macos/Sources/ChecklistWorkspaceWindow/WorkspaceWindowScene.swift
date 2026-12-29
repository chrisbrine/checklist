import ChecklistNeedsYou
import ChecklistSharedWeb
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

@MainActor @Observable
package final class WorkspaceWindowRegistry {
    package static let sceneID = "checklist-workspace"
    private static let lastWorkspaceKey = "lastWorkspaceWindowID"
    private static let managedSuitesKey = "managedWorkspaceWindowSuites"

    package let primary: WorkspaceWindowState
    package private(set) var lastWorkspaceID: UUID?
    package private(set) weak var foreground: WorkspaceWindowState?
    private let defaults: UserDefaults
    private let watchers: WatchWorkspacePeers
    private let customWindowPreferences: ((UUID) -> UserDefaults)?
    @ObservationIgnored private var activeWindows: [UUID: WorkspaceWindowState] = [:]
    @ObservationIgnored private var pendingInboxReads: Set<UUID> = []

    package init(defaults: UserDefaults = .standard, windowPreferences: ((UUID) -> UserDefaults)? = nil) {
        self.defaults = defaults
        let primary = WorkspaceWindowState(windowID: nil, preferences: defaults)
        self.primary = primary
        watchers = WatchWorkspacePeers(primary: primary.watcher)
        lastWorkspaceID = defaults.string(forKey: Self.lastWorkspaceKey).flatMap(UUID.init(uuidString:))
        self.customWindowPreferences = windowPreferences
        if windowPreferences == nil { pruneClosedSuites() }
        watchers.prepareAuxiliary = { [weak self] bootstrap, changes, generation in
            try self?.prepareAuxiliary(bootstrap, changes: changes, generation: generation)
        }
        watchers.reconcileAuxiliary = { [weak self] bootstrap, changes, generation, client in
            try await self?.reconcileAuxiliary(bootstrap, changes: changes, generation: generation, client: client)
        }
    }

    package func window(_ id: UUID?) -> WorkspaceWindowState {
        guard let id else { return primary }
        let preferences = customWindowPreferences?(id) ?? managedPreferences(for: id)
        return .init(windowID: id, preferences: preferences)
    }

    package func attach(_ state: WorkspaceWindowState) {
        guard let id = state.windowID else { return }
        if let previous = activeWindows[id], previous !== state { detach(previous) }
        activeWindows[id] = state
        watchers.register(state.watcher)
        lastWorkspaceID = id
        defaults.set(id.uuidString.lowercased(), forKey: Self.lastWorkspaceKey)
        if customWindowPreferences == nil { pruneClosedSuites() }
    }

    package func detach(_ state: WorkspaceWindowState) {
        state.saveNavigation()
        if foreground === state { foreground = nil }
        guard let id = state.windowID, activeWindows[id] === state else { return }
        activeWindows[id] = nil
        pendingInboxReads.remove(id)
        watchers.unregister(state.watcher)
        state.inbox.clear(resetScope: true)
        if customWindowPreferences == nil { pruneClosedSuites() }
    }

    package func focus(_ state: WorkspaceWindowState) { foreground = state }

    private func prepareAuxiliary(_ bootstrap: Bool, changes: [ResourceInvalidation],
                                  generation: ReconciliationGeneration) throws {
        pendingInboxReads.removeAll()
        for (id, state) in activeWindows {
            if try state.inbox.beginReconciliation(bootstrap: bootstrap, changes: changes, generation: generation) {
                pendingInboxReads.insert(id)
            }
        }
    }

    private func reconcileAuxiliary(_ bootstrap: WorkspaceBootstrap?, changes: [ResourceInvalidation],
                                    generation: ReconciliationGeneration, client: ChecklistClient) async throws {
        guard bootstrap != nil || !changes.isEmpty else { return }
        let toRead = pendingInboxReads
        pendingInboxReads.removeAll()
        for id in toRead {
            guard let state = activeWindows[id], state.destination == .needsYou else { continue }
            do {
                try await state.inbox.read(using: client, generation: generation)
            } catch {
                if activeWindows[id] === state { throw error }
            }
        }
    }

    package static func suiteName(for id: UUID) -> String {
        let bundle = Bundle.main.bundleIdentifier ?? "org.checklist.remote"
        return bundle + ".workspace." + id.uuidString.lowercased()
    }

    private func managedPreferences(for id: UUID) -> UserDefaults {
        let suite = Self.suiteName(for: id)
        var tracked = Set(defaults.stringArray(forKey: Self.managedSuitesKey) ?? [])
        if tracked.insert(suite).inserted {
            defaults.set(Array(tracked).sorted(), forKey: Self.managedSuitesKey)
        }
        return UserDefaults(suiteName: suite) ?? defaults
    }

    package func pruneClosedSuites() {
        let tracked = defaults.stringArray(forKey: Self.managedSuitesKey) ?? []
        guard !tracked.isEmpty else { return }
        var kept = Set(activeWindows.keys.map(Self.suiteName(for:)))
        if let lastWorkspaceID { kept.insert(Self.suiteName(for: lastWorkspaceID)) }
        var remaining: [String] = []
        for suite in tracked {
            if kept.contains(suite) {
                remaining.append(suite)
            } else {
                defaults.removePersistentDomain(forName: suite)
            }
        }
        if remaining != tracked { defaults.set(remaining, forKey: Self.managedSuitesKey) }
    }
}

@MainActor
package struct WorkspaceWindowScene<Content: View>: View {
    let registry: WorkspaceWindowRegistry
    let content: (WorkspaceWindowState) -> Content
    @StateObject private var stateBox: RetainedState<WorkspaceWindowState>

    package init(registry: WorkspaceWindowRegistry, windowID: UUID?, @ViewBuilder content: @escaping (WorkspaceWindowState) -> Content) {
        self.registry = registry
        self.content = content
        _stateBox = StateObject(wrappedValue: RetainedState(registry.window(windowID)))
    }

    private var state: WorkspaceWindowState { stateBox.value }

    package var body: some View {
        content(state)
            .defaultAppStorage(state.preferences)
            .environment(\.pageWebStore, state.webStore)
            .background(WorkspaceWindowFocusObserver { registry.focus(state) })
            .focusedSceneValue(\.checklistWorkspaceWindow, state)
            .onAppear { registry.attach(state) }
            .onDisappear { registry.detach(state) }
            .task(id: state.restoreKey) { await state.restoreNavigation() }
            .onChange(of: state.navigation) { state.saveNavigation() }
    }
}

private struct WorkspaceWindowFocusKey: FocusedValueKey {
    typealias Value = WorkspaceWindowState
}

extension FocusedValues {
    package var checklistWorkspaceWindow: WorkspaceWindowState? {
        get { self[WorkspaceWindowFocusKey.self] }
        set { self[WorkspaceWindowFocusKey.self] = newValue }
    }
}
