import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

@MainActor @Observable
final class WorkspaceWindowRegistry {
    static let sceneID = "checklist-workspace"
    private static let lastWorkspaceKey = "lastWorkspaceWindowID"

    let primary: WorkspaceWindowState
    private(set) var lastWorkspaceID: UUID?
    private(set) weak var foreground: WorkspaceWindowState?
    private let defaults: UserDefaults
    private let watchers: WatchWorkspacePeers
    private let windowPreferences: (UUID) -> UserDefaults
    @ObservationIgnored private var activeWindows: [UUID: WorkspaceWindowState] = [:]

    init(defaults: UserDefaults = .standard, windowPreferences: ((UUID) -> UserDefaults)? = nil) {
        self.defaults = defaults
        let primary = WorkspaceWindowState(windowID: nil, preferences: defaults)
        self.primary = primary
        watchers = WatchWorkspacePeers(primary: primary.watcher)
        lastWorkspaceID = defaults.string(forKey: Self.lastWorkspaceKey).flatMap(UUID.init(uuidString:))
        self.windowPreferences = windowPreferences ?? Self.preferences
        watchers.prepareAuxiliary = { [weak self] bootstrap, changes, generation in
            try self?.prepareAuxiliary(bootstrap, changes: changes, generation: generation)
        }
        watchers.reconcileAuxiliary = { [weak self] bootstrap, changes, generation, client in
            try await self?.reconcileAuxiliary(bootstrap, changes: changes, generation: generation, client: client)
        }
    }

    func window(_ id: UUID?) -> WorkspaceWindowState {
        guard let id else { return primary }
        return .init(windowID: id, preferences: windowPreferences(id))
    }

    func attach(_ state: WorkspaceWindowState) {
        guard let id = state.windowID else { return }
        if let previous = activeWindows[id], previous !== state { detach(previous) }
        activeWindows[id] = state
        watchers.register(state.watcher)
        lastWorkspaceID = id
        defaults.set(id.uuidString.lowercased(), forKey: Self.lastWorkspaceKey)
    }

    func detach(_ state: WorkspaceWindowState) {
        state.saveNavigation()
        if foreground === state { foreground = nil }
        guard let id = state.windowID, activeWindows[id] === state else { return }
        activeWindows[id] = nil
        watchers.unregister(state.watcher)
        state.inbox.clear(resetScope: true)
        state.agents.hide()
    }

    func focus(_ state: WorkspaceWindowState) { foreground = state }

    private func prepareAuxiliary(_ bootstrap: Bool, changes: [ResourceInvalidation],
                                  generation: ReconciliationGeneration) throws {
        for state in activeWindows.values {
            _ = try state.inbox.beginReconciliation(bootstrap: bootstrap, changes: changes, generation: generation)
        }
    }

    private func reconcileAuxiliary(_ bootstrap: WorkspaceBootstrap?, changes: [ResourceInvalidation],
                                    generation: ReconciliationGeneration, client: ChecklistClient) async throws {
        guard bootstrap != nil || !changes.isEmpty else { return }
        for (id, state) in activeWindows {
            guard activeWindows[id] === state else { continue }
            do {
                switch state.destination {
                case .needsYou: try await state.inbox.read(using: client, generation: generation)
                case .agents: try await state.agents.reconcile(bootstrap, changes: changes, generation: generation, client: client)
                default: break
                }
            } catch {
                if activeWindows[id] === state { throw error }
            }
        }
    }

    private static func preferences(_ id: UUID) -> UserDefaults {
        let bundle = Bundle.main.bundleIdentifier ?? "org.checklist.remote"
        let suite = bundle + ".workspace." + id.uuidString.lowercased()
        // The suite is generated from an app identifier and UUID.
        return UserDefaults(suiteName: suite)!
    }
}

@MainActor
struct WorkspaceWindowScene<Content: View>: View {
    let registry: WorkspaceWindowRegistry
    let content: (WorkspaceWindowState) -> Content
    @State private var state: WorkspaceWindowState

    init(registry: WorkspaceWindowRegistry, windowID: UUID?, @ViewBuilder content: @escaping (WorkspaceWindowState) -> Content) {
        self.registry = registry
        self.content = content
        _state = State(initialValue: registry.window(windowID))
    }

    var body: some View {
        content(state)
            .defaultAppStorage(state.preferences)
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
    var checklistWorkspaceWindow: WorkspaceWindowState? {
        get { self[WorkspaceWindowFocusKey.self] }
        set { self[WorkspaceWindowFocusKey.self] = newValue }
    }
}

