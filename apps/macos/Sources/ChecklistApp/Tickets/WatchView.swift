import ChecklistTransport
import SwiftUI

struct WatchView: View {
    let model: WatchModel
    let connectionLabel: String
    @FocusState private var focus: WatchFocus?
    @State private var includeArchivedEpics = false
    @State private var selection = TicketListSelection()
    @State private var pointerOverTickets = false

    var body: some View {
        GeometryReader { geometry in
            ZStack(alignment: .trailing) {
                listing
                    .disabled(model.navigation.current != nil)
                    .accessibilityHidden(model.navigation.current != nil)
                if let current = model.navigation.current {
                    Color.clear.contentShape(Rectangle()).onTapGesture(perform: model.close)
                        .accessibilityHidden(true)
                    WatchDetailPane(model: model, entry: current, focus: $focus)
                        .frame(width: max(0, min(560, geometry.size.width - 2 * Spacing.row)))
                        .padding(Spacing.row)
                }
            }
        }
        .onChange(of: model.navigation.focusRevision, initial: true) { _, _ in restoreFocus() }
        .onChange(of: model.query) { _, _ in resetTicketInteraction() }
        .onChange(of: ticketInteractionActive) { _, active in
            selection.holdUpdates(active, on: model.tickets.value)
        }
        .onChange(of: model.status) { _, status in
            if status == .revoked || status == .authenticationRequired || status == .resynchronizing { resetTicketInteraction() }
        }
        .onChange(of: model.tickets.value?.readID) { _, _ in observeTicketPage() }
        .onChange(of: model.tickets.value?.tasks.count) { _, _ in observeTicketPage() }
        .onChange(of: model.detail.value != nil) { _, ready in
            if ready { restoreFocus() }
        }
        .focusedSceneValue(\.checklistTicketTraversal, TicketTraversal(canMove: canMoveTicket, move: moveTicket))
        .toolbar {
            ToolbarItem {
                if readFailed {
                    Button("Retry read", systemImage: "arrow.clockwise", action: model.refresh)
                        .disabled(!model.canRefresh)
                }
            }
            ToolbarItem {
                Button("Find", systemImage: "magnifyingglass") { focus = .search }
                    .keyboardShortcut("f", modifiers: .command)
                    .disabled(model.navigation.current != nil || model.tab != .tickets)
            }
            ToolbarItem { ticketNavigation }
        }
    }

    private var readFailed: Bool {
        if model.navigation.current != nil {
            return model.detail.hasFailed || model.detail.value?.issues.isEmpty == false
        }
        return model.tab == .tickets ? model.tickets.hasFailed : model.epics.hasFailed
    }

    private var listing: some View {
        VStack(alignment: .leading, spacing: Spacing.none) {
            projectTab
            listingHeader
            Divider()
            if model.status == .stale || model.status == .waitingForReconciliation {
                Label("Offline. Displayed information may be out of date.", systemImage: "wifi.slash")
                    .foregroundStyle(Color.checklistSecondaryText).padding(Spacing.control)
                    .help(connectionLabel)
            }
            if model.tab == .tickets { ticketList } else { epicList }
        }
    }

    private var listingHeader: some View {
        VStack(alignment: .leading, spacing: Spacing.row) {
            HStack(alignment: .firstTextBaseline) {
                Text(listingTitle)
                    .checklistFont(.pageTitle).accessibilityAddTraits(.isHeader)
                Spacer()
                if let project = model.selectedProject {
                    Button("Project info", systemImage: "info.circle") { model.open(.project(project)) }
                        .focused($focus, equals: .row(.project(project)))
                }
            }
            if model.tab == .tickets {
                ticketControls
                selectionControls
            }
        }
        .padding(Spacing.section)
    }

    private var listingTitle: String {
        if model.tab == .epics { return "Epics" }
        return model.project?.title ?? (model.selectedProject == nil ? "All Tickets" : "Project")
    }

    @ViewBuilder
    private var projectTab: some View {
        if model.selectedProject != nil {
            HStack(spacing: Spacing.tight) {
                ForEach(WatchTab.allCases, id: \.self) { tabButton($0) }
                Spacer()
            }
            .padding(.horizontal, Spacing.section)
            Divider()
        }
    }

    private func tabButton(_ tab: WatchTab) -> some View {
        let selected = model.tab == tab
        return Button { model.selectTab(tab) } label: {
            Text(tab.rawValue).checklistFont(.bodyStrong)
                .foregroundStyle(selected ? Color.checklistAccentText : Color.checklistSecondaryText)
                .padding(.horizontal, Spacing.group)
                .padding(.vertical, Spacing.control)
                .overlay(alignment: .bottom) {
                    if selected { Rectangle().fill(Color.checklistAccent).frame(height: 2) }
                }
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }

    private var ticketControls: some View {
        ViewThatFits(in: .horizontal) {
            HStack { search; Spacer(minLength: 8); listMenus }
            VStack(alignment: .leading) { search; listMenus }
        }
    }

    private var listMenus: some View {
        HStack {
            TicketListFilterMenu(model: model)
            TicketViewMenu(model: model)
            ticketSurface
        }
    }

    private var ticketSurface: some View {
        Picker("Ticket view", selection: Binding(get: { model.query.surface }, set: {
            var next = model.query
            next.surface = $0
            next.status = "all"
            model.setQuery(next)
        })) {
            ForEach(WatchTicketSurface.allCases, id: \.self) { surface in
                Text(surface == .current ? "Incomplete" : surface.rawValue).tag(surface)
            }
        }
        .labelsHidden()
        .fixedSize()
    }

    private var ticketList: some View {
        WatchTicketList(model: model, focus: $focus, page: heldPage, selection: selection, toggleSelection: toggleSelection)
            .onHover { pointerOverTickets = $0 }
    }

    private var epicList: some View {
        VStack(alignment: .leading, spacing: Spacing.none) {
            Toggle("Include archived Epics", isOn: $includeArchivedEpics)
                .padding(.horizontal, Spacing.section)
                .padding(.vertical, Spacing.small)
            load(model.epics) { epics in
                let shown = epics.filter { includeArchivedEpics || $0.value["archived"].bool != true }
                if shown.isEmpty {
                    empty(epics.isEmpty ? "No Epics" : "No active Epics on this page")
                } else {
                    epicRows(shown)
                }
                paging(previous: model.epicPreviousAvailable ? { model.pageEpics(forward: false) } : nil,
                       next: model.epicNext == nil ? nil : { model.pageEpics(forward: true) })
            }
        }
    }

    private func epicRows(_ epics: [WatchRow]) -> some View {
        ScrollViewReader { proxy in
            ScrollView { epicCards(epics) }
            .onChange(of: model.navigation.focusRevision) { _, _ in scrollToFocusedRow(proxy) }
        }
    }

    private func epicCards(_ epics: [WatchRow]) -> some View {
        VStack(spacing: Spacing.control) {
            ForEach(epics) { epicButton($0) }
        }
        .padding(Spacing.section)
    }

    private func epicButton(_ row: WatchRow) -> some View {
        let target = WatchDestination.epic(row.id)
        return Button { model.open(target) } label: { WatchEpicRow(row: row) }
            .buttonStyle(.plain)
            .id(target)
            .focused($focus, equals: .row(target))
    }

    private func scrollToFocusedRow(_ proxy: ScrollViewProxy) {
        if model.navigation.current == nil, case .row(let row) = model.navigation.focus {
            proxy.scrollTo(row)
        }
    }

    private func restoreFocus() {
        let destination = model.navigation.focus
        Task { @MainActor in
            await Task.yield()
            guard destination == model.navigation.focus else { return }
            focus = destination
        }
    }
}

private extension WatchLoad {
    var hasFailed: Bool { if case .failed = self { true } else { false } }
}

private extension WatchView {
    var ticketInteractionActive: Bool {
        if case .row(.ticket(_))? = focus { return true }
        return pointerOverTickets
    }

    func resetTicketInteraction() {
        selection = .init()
        selection.holdUpdates(ticketInteractionActive, on: nil)
    }

    var heldPage: WatchTicketPage? {
        guard model.status == .current, let projects = model.projects.value else { return nil }
        let scope = Set(projects.map { $0.id.project.opaqueID })
        return selection.heldPage(replacing: model.tickets.value, projects: scope)
    }

    var selectionControls: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            selectionButtons
            TicketBulkControls(model: model, selected: selection.ids, rows: (heldPage ?? model.tickets.value)?.tasks ?? []) {
                selection.clear()
                applyTicketUpdates()
                model.refresh()
            }
        }
    }

    var selectionButtons: some View {
        HStack {
            Button(selection.active ? "Finish selecting" : "Select tickets", action: changeSelectionMode)
            if selection.active {
                Text("\(selection.ids.count) selected")
                Button("Select shown", action: selectShown)
                Button("Clear", action: clearSelection).disabled(selection.ids.isEmpty)
            }
            if heldPage != nil { Button("Apply ticket updates", action: applyTicketUpdates) }
        }
        .checklistFont(.callout)
    }

    func changeSelectionMode() {
        if selection.active { resetTicketInteraction() }
        else { selection.begin(on: model.tickets.value) }
    }

    func selectShown() {
        guard let page = heldPage ?? model.tickets.value else { return }
        selection.select(visibleTicketRows(page, in: model).map(\.id))
    }

    func clearSelection() { selection.clear() }
    func applyTicketUpdates() { selection.apply(model.tickets.value) }
    func observeTicketPage() { selection.observe(model.tickets.value) }

    func toggleSelection(_ id: WatchID, extendsRange: Bool) {
        guard let page = heldPage ?? model.tickets.value else { return }
        if !selection.active { selection.begin(on: page) }
        selection.toggle(id, extendsRange: extendsRange, rows: visibleTicketRows(page, in: model).map(\.id))
    }

    var ticketNavigation: some View {
        Menu("Navigate tickets", systemImage: "arrow.up.arrow.down") {
            Button("Previous Ticket") { moveTicket(-1) }
            Button("Next Ticket") { moveTicket(1) }
        }
        .disabled(!canMoveTicket)
    }

    var canMoveTicket: Bool {
        guard model.tab == .tickets, let page = heldPage ?? model.tickets.value else { return false }
        return !visibleTicketRows(page, in: model).isEmpty
    }

    func moveTicket(_ direction: Int) {
        guard let page = heldPage ?? model.tickets.value else { return }
        let rows = visibleTicketRows(page, in: model)
        let selected = model.navigation.current?.destination
        let focused = rows.firstIndex { selected == .ticket($0.id) || (selected == nil && focus == .row(.ticket($0.id))) }
        let destination = focused.map { $0 + direction } ?? (direction > 0 ? 0 : rows.count - 1)
        guard rows.indices.contains(destination) else { return }
        model.close()
        model.open(.ticket(rows[destination].id))
    }

    var search: some View {
        HStack(spacing: Spacing.tight) {
            TextField("Search tickets", text: Binding(get: { model.query.text }, set: changeSearch))
                .textFieldStyle(.roundedBorder)
                .focused($focus, equals: .search)
                .frame(minWidth: 145)
            if !model.query.text.isEmpty {
                Button("Clear search", systemImage: "xmark.circle.fill") { changeSearch(""); focus = .search }
                    .labelStyle(.iconOnly).buttonStyle(.borderless)
            }
        }
    }

    func changeSearch(_ text: String) {
        var next = model.query
        next.text = text
        model.setQuery(next, debounce: !text.isEmpty)
    }
}

struct TicketTraversal {
    let canMove: Bool
    let move: @MainActor (Int) -> Void
}

private struct TicketTraversalFocus: FocusedValueKey {
    typealias Value = TicketTraversal
}

extension FocusedValues {
    var checklistTicketTraversal: TicketTraversal? {
        get { self[TicketTraversalFocus.self] }
        set { self[TicketTraversalFocus.self] = newValue }
    }
}

func epicCount(_ epic: WatchRow) -> String {
    let count = epic.value["member_count"].integer ?? Int64(epic.value["task_ids"].array.count)
    return count == 1 ? "1 ticket" : "\(count) tickets"
}

func statusCounts(_ row: WatchRow, activeOnly: Bool = false) -> String {
    row.value["member_status_counts"].array.compactMap {
        guard !activeOnly || $0["category"].string == "active",
              let name = $0.text("name", "category"), let count = $0["count"].integer else { return nil }
        return "\(name) \(count)"
    }.joined(separator: " · ")
}

@ViewBuilder
func load<Value, Content: View>(_ state: WatchLoad<Value>,
                               @ViewBuilder content: (Value) -> Content) -> some View {
    switch state {
    case .loading: ProgressView("Loading…").padding(12)
    case .loaded(let value): content(value)
    case .failed(let issue): empty(issue.title, icon: issue == .denied ? "lock" : "exclamationmark.circle")
    }
}

func empty(_ title: String, icon: String = "tray") -> some View {
    Label(title, systemImage: icon)
        .foregroundStyle(.secondary)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .padding(12)
}

@MainActor @ViewBuilder
func paging(previous: (() -> Void)?, next: (() -> Void)?) -> some View {
    if previous != nil || next != nil {
        HStack {
            Button("Previous", systemImage: "chevron.left") { previous?() }.disabled(previous == nil)
            Spacer()
            Button("Next", systemImage: "chevron.right") { next?() }.disabled(next == nil)
        }
        .padding(12)
    }
}
