import ChecklistTransport
import SwiftUI

struct WatchView: View {
    let model: WatchModel
    let connectionLabel: String
    @State private var columns = NavigationSplitViewVisibility.automatic
    @State private var showArchivedProjects = false
    @FocusState private var focus: WatchFocus?
    @Environment(\.dynamicTypeSize) private var textSize

    var body: some View {
        NavigationSplitView(columnVisibility: $columns) {
            List {
                scopeButton("All Tickets", icon: "tray.full", id: nil)
                Section("Projects") {
                    load(model.projects) { projects in
                        if projects.isEmpty { Text("No projects").foregroundStyle(.secondary) }
                        ForEach(projects.filter { $0.value["archived"].bool != true }) {
                            scopeButton($0.title, icon: "folder", id: $0.id)
                        }
                        let archived = projects.filter { $0.value["archived"].bool == true }
                        if !archived.isEmpty {
                            DisclosureGroup("Archived projects", isExpanded: $showArchivedProjects) {
                                ForEach(archived) { scopeButton($0.title, icon: "archivebox", id: $0.id) }
                            }
                        }
                    }
                }
            }
            .listStyle(.sidebar)
            .navigationSplitViewColumnWidth(min: 158, ideal: 198, max: 260)
            .safeAreaInset(edge: .bottom) {
                Text(connectionLabel)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(12)
                    .background(.bar)
            }
        } detail: {
            ZStack {
                listing
                    .disabled(model.navigation.current != nil)
                    .accessibilityHidden(model.navigation.current != nil)
                if let current = model.navigation.current {
                    detail(current)
                        .background(.background)
                }
            }
        }
        .font(textSize.isAccessibilitySize ? .system(size: 22) : .body)
        .onChange(of: model.navigation.focusRevision, initial: true) { _, _ in restoreFocus() }
        .onChange(of: model.detail.value != nil) { _, ready in
            if ready { restoreFocus() }
        }
        .toolbar {
            ToolbarItem {
                Button("Find", systemImage: "magnifyingglass") { focus = .search }
                    .keyboardShortcut("f", modifiers: .command)
                    .disabled(model.navigation.current != nil || model.tab != .tickets)
            }
            ToolbarItem {
                Button("Refresh", systemImage: "arrow.clockwise", action: model.refresh)
                    .keyboardShortcut("r", modifiers: .command)
                    .disabled(!model.canRefresh)
            }
        }
    }

    private func scopeButton(_ title: String, icon: String, id: WatchID?) -> some View {
        Button { model.selectProject(id) } label: {
            Label(title, systemImage: icon)
                .fontWeight(model.selectedProject == id ? .semibold : .regular)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(model.selectedProject == id ? .isSelected : [])
    }

    private var listing: some View {
        VStack(alignment: .leading, spacing: 0) {
            VStack(alignment: .leading, spacing: 10) {
                HStack(alignment: .firstTextBaseline) {
                    Text(model.project?.title ?? (model.selectedProject == nil ? "All Tickets" : "Project"))
                        .font(.title2.bold()).accessibilityAddTraits(.isHeader)
                    Spacer()
                    if let project = model.selectedProject {
                        Button("Project info", systemImage: "info.circle") { model.open(.project(project)) }
                            .focused($focus, equals: .row(.project(project)))
                    }
                }
                if model.selectedProject != nil {
                    Picker("Project tab", selection: Binding(get: { model.tab }, set: model.selectTab)) {
                        ForEach(WatchTab.allCases, id: \.self) { Text($0.rawValue).tag($0) }
                    }
                    .pickerStyle(.segmented)
                    .labelsHidden()
                }
                if model.tab == .tickets {
                    ticketControls
                    if let session = model.query.actualAssignee {
                        HStack {
                            Text("Actual assignee · \(session)").lineLimit(1).truncationMode(.middle)
                            Button("Clear assignee filter", systemImage: "xmark.circle") {
                                var next = model.query
                                next.actualAssignee = nil
                                model.setQuery(next)
                            }
                        }
                        .font(.subheadline)
                    }
                }
            }
            .padding(14)
            Divider()
            if model.status == .stale || model.status == .waitingForReconciliation {
                Label("Offline. Displayed information may be out of date.", systemImage: "wifi.slash")
                    .foregroundStyle(.secondary).padding(12)
            }
            if model.tab == .tickets { ticketList } else { epicList }
        }
    }

    private var ticketControls: some View {
        ViewThatFits(in: .horizontal) {
            HStack { search; Spacer(minLength: 8); filters; closedToggle }
            VStack(alignment: .leading) {
                search
                HStack { filters; closedToggle }
            }
        }
    }

    private var search: some View {
        TextField("Search tickets", text: Binding(get: { model.query.text }, set: {
            var next = model.query
            next.text = $0
            model.setQuery(next, debounce: true)
        }))
        .textFieldStyle(.roundedBorder)
        .focused($focus, equals: .search)
        .frame(minWidth: 145)
    }

    private var filters: some View {
        Menu("Filters", systemImage: "line.3.horizontal.decrease.circle") {
            Menu("Status") {
                filter("All statuses", value: "all", at: \.status)
                filter("Active", value: "active", at: \.status)
                ForEach(model.tickets.value?.facets["statuses"] ?? []) { row in
                    filter(row.title, value: row.id.id, at: \.status)
                }
            }
            Menu("Tags") {
                filter("All tags", value: "all", at: \.tag)
                ForEach(model.tickets.value?.facets["tags"] ?? []) { row in
                    filter(row.title, value: row.id.id, at: \.tag)
                }
            }
            Menu("Epic") {
                optionalFilter("All Epics", id: nil, at: \.epic)
                ForEach(model.tickets.value?.facets["epics"] ?? []) { row in
                    optionalFilter(row.title, id: row.id.id, at: \.epic)
                }
            }
            Menu("Triage") {
                optionalFilter("All Triages", id: nil, at: \.triage)
                ForEach(model.tickets.value?.facets["filter_triages"] ?? []) { row in
                    optionalFilter(row.title, id: row.id.id, at: \.triage)
                }
            }
        }
    }

    private func filter<T>(_ title: String, value: T, at path: WritableKeyPath<WatchQuery, T>,
                           identity: (T) -> OpaqueID?) -> some View {
        let isSelected = identity(model.query[keyPath: path]) == identity(value)
        return Button {
            var next = model.query
            next[keyPath: path] = value
            model.setQuery(next)
        } label: {
            if isSelected { Label(title, systemImage: "checkmark") }
            else { Text(title) }
        }
    }

    private func filter(_ title: String, value: String, at path: WritableKeyPath<WatchQuery, String>) -> some View {
        filter(title, value: value, at: path, identity: { $0.opaqueID })
    }

    private func optionalFilter(_ title: String, id: String?, at path: WritableKeyPath<WatchQuery, String?>) -> some View {
        filter(title, value: id, at: path, identity: { $0.opaqueID })
    }

    private var closedToggle: some View {
        Toggle("Done / Archived", isOn: Binding(get: { model.query.archived }, set: {
            var next = model.query
            next.archived = $0
            next.status = "all"
            model.setQuery(next)
        }))
    }

    private var ticketList: some View {
        load(model.tickets) { page in
            VStack(alignment: .leading, spacing: 0) {
                HStack {
                    Text(model.query.status == "active" ? "Active (\(page.matched))" : "\(page.matched) of \(page.scoped) tickets")
                        .font(.subheadline).foregroundStyle(.secondary)
                    Spacer()
                    if let notice = model.pageNotice { Text(notice).font(.footnote) }
                }
                .padding(.horizontal, 14).padding(.vertical, 6)
                if page.tasks.isEmpty && page.triages.isEmpty {
                    empty("No matching tickets")
                } else {
                    ScrollViewReader { proxy in
                        List {
                            let activeOnly = model.query.status == "active"
                            ForEach(page.triages) { row in
                                DisclosureGroup(isExpanded: Binding(get: { model.expandedTriages.contains(row.id) }, set: { _ in
                                    model.toggle(row.id)
                                })) {
                                    ForEach(page.members(in: row)) { member in
                                        if !activeOnly || member.category == "active" {
                                            ticketButton(member, in: page)
                                        }
                                    }
                                } label: {
                                    Button {
                                        model.open(.triage(row.id))
                                    } label: {
                                        VStack(alignment: .leading, spacing: 3) {
                                            Text(row.title).fontWeight(.semibold)
                                            Text(row.orchestrator).foregroundStyle(.secondary)
                                            let statuses = statusCounts(row, activeOnly: activeOnly)
                                            if !statuses.isEmpty { Text(statuses).font(.callout).foregroundStyle(.secondary) }
                                        }
                                    }
                                    .buttonStyle(.plain)
                                    .id(WatchDestination.triage(row.id))
                                    .focused($focus, equals: .row(.triage(row.id)))
                                }
                            }
                            ForEach(Array(statusGroups(page.ordinary, activeOnly: activeOnly).enumerated()), id: \.offset) { _, group in
                                Section(group.title) {
                                    ForEach(group.rows) { ticketButton($0, in: page) }
                                }
                            }
                        }
                        .listStyle(.inset)
                        .onChange(of: model.navigation.focusRevision) { _, _ in
                            if model.navigation.current == nil, case .row(let row) = model.navigation.focus {
                                proxy.scrollTo(row)
                            }
                        }
                    }
                }
                paging(previous: page.previous.map { token in { model.pageTickets(token) } },
                       next: page.next.map { token in { model.pageTickets(token) } })
            }
        }
    }

    private func ticketButton(_ row: WatchRow, in page: WatchTicketPage) -> some View {
        let triage = page.triages.first { page.members(in: $0).contains(where: { $0.id == row.id }) }
        return rowButton(.ticket(row.id), title: [row.value.text("key"), row.title].compactMap { $0 }.joined(separator: " · "),
                         subtitle: [row.status, model.selectedProject == nil ?
                            model.projects.value?.first { $0.id.project.opaqueID == row.id.project.opaqueID }?.title : nil, triage?.title]
                            .compactMap { $0 }.joined(separator: " · "))
    }

    private var epicList: some View {
        load(model.epics) { epics in
            VStack(spacing: 0) {
                if epics.isEmpty { empty("No Epics") }
                else {
                    ScrollViewReader { proxy in
                        List(epics) { row in
                            rowButton(.epic(row.id), title: row.title, subtitle: epicCount(row))
                        }
                        .listStyle(.inset)
                        .onChange(of: model.navigation.focusRevision) { _, _ in
                            if model.navigation.current == nil, case .row(let row) = model.navigation.focus {
                                proxy.scrollTo(row)
                            }
                        }
                    }
                }
                paging(previous: model.epicPreviousAvailable ? { model.pageEpics(forward: false) } : nil,
                       next: model.epicNext == nil ? nil : { model.pageEpics(forward: true) })
            }
        }
    }

    private func detail(_ current: WatchNavigation.Entry) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                if model.navigation.entries.count > 1 {
                    Button("Back", systemImage: "chevron.left", action: model.back)
                        .keyboardShortcut("[", modifiers: .command)
                }
                Spacer()
                Button("Close", systemImage: "xmark", action: model.close)
                    .keyboardShortcut(.escape, modifiers: [])
                    .focused($focus, equals: .pane)
            }
            .padding(12)
            Divider()
            if model.status == .stale || model.status == .waitingForReconciliation {
                Text(WatchIssue.stale.title).foregroundStyle(.secondary).padding(12)
            }
            load(model.detail) { detail in
                ScrollView {
                    WatchDetailView(model: model, entry: current, detail: detail, focus: $focus)
                        .padding(16)
                        .frame(maxWidth: 900, alignment: .leading)
                        .frame(maxWidth: .infinity, alignment: .center)
                }
                .defaultScrollAnchor(.top)
                .id(current.destination)
            }
        }
    }

    private func rowButton(_ destination: WatchDestination, title: String, subtitle: String?) -> some View {
        Button { model.open(destination) } label: {
            VStack(alignment: .leading, spacing: 3) {
                Text(title).fontWeight(.medium)
                if let subtitle { Text(subtitle).font(.callout).foregroundStyle(.secondary) }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .id(destination)
        .focused($focus, equals: .row(destination))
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

struct WatchStatusGroup {
    let title: String
    var rows: [WatchRow]
}

func statusGroups(_ rows: [WatchRow], activeOnly: Bool = false) -> [WatchStatusGroup] {
    var groups: [WatchStatusGroup] = []
    for row in rows where !activeOnly || row.category == "active" {
        let title = switch row.category {
        case "active": "Active"
        case "queued" where row.value["readiness"].string == "draft": "Drafts"
        default: row.status
        }
        if let last = groups.indices.last, groups[last].title == title { groups[last].rows.append(row) }
        else { groups.append(WatchStatusGroup(title: title, rows: [row])) }
    }
    return groups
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
