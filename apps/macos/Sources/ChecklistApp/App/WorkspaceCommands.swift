import SwiftUI

struct WorkspaceCommands: Commands {
    let runtime: ChecklistRuntime
    @FocusedValue(\.checklistWorkspaceWindow) private var focused
    @FocusedValue(\.sharedPage) private var page
    @FocusedValue(\.checklistTicketTraversal) private var traversal
    @Environment(\.openWindow) private var openWindow
    @Environment(\.openSettings) private var openSettings
    @AppStorage("checklist.textScale") private var scale = 1.0

    var body: some Commands {
        CommandGroup(replacing: .newItem) {
            Button("New Ticket…", action: capture).keyboardShortcut("n")
            Button("New Project…") { active.sheet = .newProject; ensureWorkspace() }
                .keyboardShortcut("n", modifiers: [.command, .shift])
                .disabled(runtime.connection.settingsClient == nil)
            Button("New Window") { openWindow(id: WorkspaceWindowRegistry.sceneID, value: UUID()) }
                .keyboardShortcut("n", modifiers: [.command, .option])
            Button("Reopen Last Workspace", action: reopen).disabled(runtime.windows.lastWorkspaceID == nil)
        }
        CommandGroup(replacing: .appSettings) {
            Button("Settings…", action: settings).keyboardShortcut(",")
        }
        CommandGroup(after: .toolbar) {
            Button("Bigger Text") { scale = WorkspaceTextScale.adjusted(scale, by: 0.1) }.keyboardShortcut("+")
            Button("Smaller Text") { scale = WorkspaceTextScale.adjusted(scale, by: -0.1) }.keyboardShortcut("-")
            Button("Actual Text Size") { scale = 1 }.keyboardShortcut("0")
        }
        CommandMenu("Navigate") {
            WorkspaceDestinationButtons(state: active, ensureWorkspace: ensureWorkspace)
            Divider()
            TicketNavigationButtons(state: active, page: page, traversal: traversal)
            Button("Refresh", action: refresh).keyboardShortcut("r")
                .disabled(page == nil && active.watcher.status == .current && !active.watcher.canRefresh)
        }
    }

    private var active: WorkspaceWindowState { focused ?? runtime.windows.primary }

    private func capture() {
        if let focused { focused.sheet = .capture }
        else { runtime.quick.show() }
    }

    private func settings() {
        if let focused { focused.sheet = .settings }
        else { openSettings() }
    }

    private func reopen() {
        if let id = runtime.windows.lastWorkspaceID { openWindow(id: WorkspaceWindowRegistry.sceneID, value: id) }
    }

    private func ensureWorkspace() {
        if focused == nil { openWindow(id: "checklist") }
    }

    private func refresh() {
        if let page { page.refresh(); return }
        if active.watcher.status == .current { active.watcher.refresh(); active.inbox.invalidate() }
        else { runtime.reconnect() }
    }
}

struct WorkspaceDestinationButtons: View {
    let state: WorkspaceWindowState
    let ensureWorkspace: () -> Void

    var body: some View {
        Button("Overview") { navigate(.overview) }.keyboardShortcut("1")
        Button("Needs You") { navigate(.needsYou) }.keyboardShortcut("2")
    }

    private func navigate(_ destination: WorkspaceDestination) {
        state.mediaProject = nil
        state.destination = destination
        if destination == .needsYou { state.needsYou.arrive() }
        ensureWorkspace()
    }
}

struct TicketNavigationButtons: View {
    let state: WorkspaceWindowState
    let page: PageCommands?
    let traversal: TicketTraversal?

    var body: some View {
        if let page {
            Button("Find…", action: page.find).keyboardShortcut("f")
            Button("Back") { state.back(on: page) }.keyboardShortcut("[")
        } else {
            Button("Back", action: state.watcher.back).disabled(state.watcher.navigation.current == nil)
        }
        let move = state.ticketMove(page: page, native: traversal)
        Button("Previous Ticket") { move?(-1) }.keyboardShortcut(.upArrow, modifiers: [.option, .command])
            .disabled(move == nil)
        Button("Next Ticket") { move?(1) }.keyboardShortcut(.downArrow, modifiers: [.option, .command])
            .disabled(move == nil)
    }
}

extension WorkspaceWindowState {
    func back(on page: PageCommands) {
        if destination == .tickets && !reviewsMedia { page.ask(.back) }
        else { page.back() }
    }

    /// The mounted page owns the visible order, including filters and expanded Triages.
    func ticketMove(page: PageCommands?, native: TicketTraversal?) -> (@MainActor (Int) -> Void)? {
        guard destination == .tickets, watcher.tab == .tickets, !reviewsMedia else { return nil }
        if let page { return { page.ask(.move, String($0)) } }
        if let native { return native.canMove ? native.move : nil }
        guard watcher.tickets.value?.tasks.isEmpty == false else { return nil }
        return moveNativeTicket
    }

    private func moveNativeTicket(_ direction: Int) {
        guard let page = watcher.tickets.value else { return }
        let rows = visibleTicketRows(page, in: watcher)
        let current = watcher.navigation.current?.destination
        let index = rows.firstIndex { current == .ticket($0.id) }
        let next = index.map { $0 + direction } ?? (direction > 0 ? 0 : rows.count - 1)
        guard rows.indices.contains(next) else { return }
        watcher.close()
        watcher.open(.ticket(rows[next].id))
    }
}

