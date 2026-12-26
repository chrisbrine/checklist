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
            Button("Overview") { navigate(.overview) }.keyboardShortcut("1")
            Button("Needs You") { navigate(.needsYou) }.keyboardShortcut("2")
            Divider()
            if let page {
                Button("Find…", action: page.find).keyboardShortcut("f")
                Button("Back", action: page.back).keyboardShortcut("[")
            } else {
                Button("Back", action: active.watcher.back).disabled(active.watcher.navigation.current == nil)
            }
            Button("Previous Ticket") { moveTicket(-1) }.keyboardShortcut(.upArrow, modifiers: [.option, .command])
                .disabled(!canMove)
            Button("Next Ticket") { moveTicket(1) }.keyboardShortcut(.downArrow, modifiers: [.option, .command])
                .disabled(!canMove)
            Button("Refresh", action: refresh).keyboardShortcut("r")
                .disabled(page == nil && active.watcher.status == .current && !active.watcher.canRefresh)
        }
    }

    private var active: WorkspaceWindowState { focused ?? runtime.windows.primary }

    private var canMove: Bool {
        guard active.destination == .tickets, active.watcher.tab == .tickets, !active.reviewsMedia else { return false }
        return traversal?.canMove ?? (active.watcher.tickets.value?.tasks.isEmpty == false)
    }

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

    private func navigate(_ destination: WorkspaceDestination) {
        active.mediaProject = nil
        active.destination = destination
        if destination == .needsYou { active.needsYou.arrive() }
        ensureWorkspace()
    }

    private func refresh() {
        if let page { page.refresh(); return }
        if active.watcher.status == .current { active.watcher.refresh(); active.inbox.invalidate() }
        else { runtime.reconnect() }
    }

    private func moveTicket(_ direction: Int) {
        if let traversal { traversal.move(direction); return }
        let watcher = active.watcher
        guard canMove, let page = watcher.tickets.value else { return }
        let rows = visibleTicketRows(page, in: watcher)
        let current = watcher.navigation.current?.destination
        let index = rows.firstIndex { current == .ticket($0.id) }
        let next = index.map { $0 + direction } ?? (direction > 0 ? 0 : rows.count - 1)
        guard rows.indices.contains(next) else { return }
        watcher.close()
        watcher.open(.ticket(rows[next].id))
    }
}

