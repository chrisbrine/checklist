import ChecklistIntegrations
import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

package struct TicketListFilterMenu: View {
    private let model: WatchModel
    @State private var workerPicker: TicketAssigneeRole?
    @State private var workerLabels: [WatchID: String] = [:]

    package init(model: WatchModel) { self.model = model }

    package var body: some View {
        Menu("Filters", systemImage: "line.3.horizontal.decrease.circle") {
            activeSelections
            statuses
            tags
            assigneeMenu(.planned)
            assigneeMenu(.actual)
            groups("Epic", facet: "epics", property: \.epic)
            groups("Triage", facet: "filter_triages", property: \.triage)
            if model.supportsSourcesFacet {
                ExternalSourceFilterView(
                    facet: model.tickets.value?.sourcesFacet, selection: sourceSelection, onChange: applySourceSelection
                )
            }
        }
        .sheet(item: $workerPicker) { role in
            TicketAssigneePicker(model: model, initialRole: role, select: chooseWorker)
        }
        .onChange(of: model.client.map(ObjectIdentifier.init)) { _, _ in
            workerLabels = [:]
            workerPicker = nil
        }
    }

    @ViewBuilder private var activeSelections: some View {
        let details = selectionLabels
        if !details.isEmpty {
            ForEach(details, id: \.self) { Text($0) }
            Button("Reset filters") { model.setQuery(model.query.resetTicketFilters) }
            Divider()
        }
        if !rows("statuses").isEmpty, model.query.project == nil {
            Text("Choosing a specific status, tag or worker opens its project.")
        }
    }

    private var selectionLabels: [String] {
        let query = model.query
        var labels: [String] = []
        if query.status != "all" {
            let name = statusOptions.first { $0.value == query.status }?.title ?? facetName(query.status, in: "statuses")
            labels.append("Status: " + name)
        }
        let tags = query.tagIDs + (query.tag == "all" ? [] : [query.tag])
        if !tags.isEmpty {
            let names = tags.map { facetName($0, in: "tags") }.joined(separator: ", ")
            labels.append("Tags (\(query.tagMode.rawValue)): \(names)")
        }
        if let epic = query.epic { labels.append("Epic: " + facetName(epic, in: "epics")) }
        if let triage = query.triage { labels.append("Triage: " + facetName(triage, in: "filter_triages")) }
        if model.supportsSourcesFacet,
           let sourceLabel = ExternalSourceFilterLogic.activeFilterLabel(
               selection: sourceSelection, facet: model.tickets.value?.sourcesFacet
           ) {
            labels.append(sourceLabel)
        }
        return labels + assigneeLabels(query)
    }

    private var sourceSelection: TicketSourceFilterSelection {
        TicketSourceFilterSelection(
            sourceProvider: model.query.sourceProvider,
            externalState: model.query.externalState.flatMap(ExternalStateFilter.init(rawValue:))
        )
    }

    private func applySourceSelection(_ selection: TicketSourceFilterSelection) {
        var next = model.query
        next.sourceProvider = selection.sourceProvider
        next.externalState = selection.externalState?.rawValue
        model.setQuery(next)
    }

    private func assigneeLabels(_ query: WatchQuery) -> [String] {
        TicketAssigneeRole.allCases.compactMap { role in
            guard let id = query[keyPath: role.property], id != "all" else { return nil }
            let name = query.project.flatMap { workerLabels[.init($0, id)] } ??
                ["human": "You", "agent": "Any worker", "unassigned": "Unassigned"][id] ?? "Selected worker"
            return role.rawValue + ": " + name
        }
    }

    private func facetName(_ id: String, in facet: String) -> String {
        if id == "none" { return "None" }
        return rows(facet).first { $0.id.id.opaqueID == id.opaqueID }?.title ?? "Unavailable selection"
    }

    private var statuses: some View {
        Menu("Status") {
            ForEach(statusOptions, id: \.value) { option in
                optionButton(option, selected: model.query.status == option.value) {
                    update(\.status, to: option.value)
                }
            }
            Divider()
            ForEach(rows("statuses")) { row in
                statusButton(row)
            }
        }
        .disabled(model.query.surface.status != nil)
    }

    private var statusOptions: [TicketFilterOption] {
        if model.query.surface.wireSurface == "archived" {
            return [("All closed", "all"), ("Done", "done"), ("Canceled", "canceled"), ("Archived", "archived")]
                .map { TicketFilterOption($0.0, $0.1) }
        }
        return [("All statuses", "all"), ("Queued", "queued"), ("Ready", "ready"), ("Drafts", "draft"),
                ("Active", "active"), ("Review", "review"), ("Blocked", "blocked"), ("All Parked types", "parked")]
            .map { TicketFilterOption($0.0, $0.1) }
    }

    private var tags: some View {
        Menu("Tags") {
            Picker("Match", selection: Binding(get: { model.query.tagMode }, set: { update(\.tagMode, to: $0) })) {
                Text("Any selected tag").tag(WatchTagMode.any)
                Text("All selected tags").tag(WatchTagMode.all)
                Text("None of the selected tags").tag(WatchTagMode.none)
            }
            Button("Clear tags", action: clearTags)
            ForEach(rows("tags")) { row in tagButton(row) }
        }
    }

    private func tagButton(_ row: WatchRow) -> some View {
        let selected = model.query.tagIDs.contains { $0.opaqueID == row.id.id.opaqueID } || model.query.tag.opaqueID == row.id.id.opaqueID
        return Toggle(label(row), isOn: Binding(get: { selected }, set: { _ in toggleTag(row) }))
            .disabled(!selected && model.query.tagIDs.count >= 100)
    }

    private func groups(_ title: String, facet: String, property: WritableKeyPath<WatchQuery, String?>) -> some View {
        Menu(title) {
            selectorButton("All", value: nil, property: property)
            selectorButton("No \(title)", value: "none", property: property)
            ForEach(rows(facet)) { row in
                optionButton(.init(label(row), row.id.id), selected: matches(row, property: property)) {
                    choose(row, property: property)
                }
            }
        }
    }

    private func assigneeMenu(_ role: TicketAssigneeRole) -> some View {
        Menu(role.rawValue) {
            selectorButton("Anyone", value: nil, property: role.property)
            selectorButton("Unassigned", value: "unassigned", property: role.property)
            selectorButton("You", value: "human", property: role.property)
            selectorButton("Any worker", value: "agent", property: role.property)
            Button("Specific worker…") { workerPicker = role }.disabled(model.client == nil)
        }
    }

    private func selectorButton(_ title: String, value: String?, property: WritableKeyPath<WatchQuery, String?>) -> some View {
        let selected = model.query[keyPath: property].opaqueID == value.opaqueID
        return optionButton(.init(title, value ?? ""), selected: selected) { update(property, to: value) }
    }

    private func statusButton(_ row: WatchRow) -> some View {
        let selected = model.query.project.opaqueID == row.id.project.opaqueID &&
            model.query.status.opaqueID == row.id.id.opaqueID
        return optionButton(.init(label(row), row.id.id), selected: selected) {
            chooseStatus(row)
        }
    }

    private func chooseStatus(_ row: WatchRow) {
        var next = prepareProject(row.id.project)
        next.status = row.id.id
        let category = row.value.text("category", "status_category") ?? ""
        guard next.surface != .trash else { model.setQuery(next); return }
        next.surface = ["done", "completed", "canceled", "cancelled"].contains(category) ? .closed : .current
        model.setQuery(next)
    }

    private func optionButton(_ option: TicketFilterOption, selected: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            if selected { Label(option.title, systemImage: "checkmark") }
            else { Text(option.title) }
        }
    }

    private func clearTags() {
        var next = model.query
        next.tag = "all"
        next.tagIDs = []
        model.setQuery(next)
    }

    private func toggleTag(_ row: WatchRow) {
        var next = prepareProject(row.id.project)
        if next.tag != "all", !next.tagIDs.contains(where: { $0.opaqueID == next.tag.opaqueID }) {
            next.tagIDs.append(next.tag)
        }
        let existing = next.tagIDs.contains { $0.opaqueID == row.id.id.opaqueID }
        if existing { next.tagIDs.removeAll { $0.opaqueID == row.id.id.opaqueID } }
        else if next.tagIDs.count < 100 { next.tagIDs.append(row.id.id) }
        next.tag = "all"
        model.setQuery(next)
    }

    private func matches(_ row: WatchRow, property: WritableKeyPath<WatchQuery, String?>) -> Bool {
        model.query.project.opaqueID == row.id.project.opaqueID && model.query[keyPath: property].opaqueID == row.id.id.opaqueID
    }

    private func choose(_ row: WatchRow, property: WritableKeyPath<WatchQuery, String?>) {
        var next = prepareProject(row.id.project)
        next[keyPath: property] = row.id.id
        model.setQuery(next)
    }

    private func chooseWorker(_ worker: TicketSessionChoice, role: TicketAssigneeRole) {
        var next = prepareProject(worker.id.project)
        next[keyPath: role.property] = worker.id.id
        workerLabels[worker.id] = worker.label
        model.setQuery(next)
    }

    private func prepareProject(_ project: String) -> WatchQuery {
        let original = model.query
        guard project.opaqueID != original.project.opaqueID else { return original }
        model.selectProject(.init(project, project))
        var next = model.query
        next.text = original.text
        next.surface = original.surface
        next.grouping = original.grouping
        next.order = original.order
        next.tagMode = original.tagMode
        return next
    }

    private func update<Value>(_ property: WritableKeyPath<WatchQuery, Value>, to value: Value) {
        var next = model.query
        next[keyPath: property] = value
        model.setQuery(next)
    }

    private func rows(_ facet: String) -> [WatchRow] {
        model.tickets.value?.facets[facet] ?? []
    }

    private func label(_ row: WatchRow) -> String {
        guard model.query.project == nil,
              let project = model.projects.value?.first(where: { $0.id.project.opaqueID == row.id.project.opaqueID })
        else { return row.title }
        return "\(row.title) · \(project.title)"
    }
}

private struct TicketFilterOption {
    let title: String
    let value: String

    init(_ title: String, _ value: String) {
        self.title = title
        self.value = value
    }
}
