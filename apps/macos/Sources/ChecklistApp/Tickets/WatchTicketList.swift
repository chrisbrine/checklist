import SwiftUI

struct WatchTicketList: View {
    let model: WatchModel
    let focus: FocusState<WatchFocus?>.Binding
    let page: WatchTicketPage?
    let selection: TicketListSelection
    let toggleSelection: (WatchID, Bool) -> Void
    @State private var showPast = false
    @State private var preview: WatchRow?

    var body: some View {
        load(page.map(WatchLoad.loaded) ?? model.tickets) { pageContent($0) }
            .sheet(item: $preview) { TicketRowsPreview(row: $0, model: model) }
    }

    private func pageContent(_ page: WatchTicketPage) -> some View {
        VStack(alignment: .leading, spacing: Spacing.none) {
            summary(page)
            rows(page)
        }
    }

    private func summary(_ page: WatchTicketPage) -> some View {
        HStack {
            Text(activeOnly ? "Active (\(page.matched))" : "\(page.matched) of \(page.scoped) tickets")
                .checklistFont(.callout).foregroundStyle(Color.checklistSecondaryText)
            Spacer()
            if let notice = model.pageNotice { Text(notice).checklistFont(.caption) }
        }
        .padding(.horizontal, Spacing.section)
        .padding(.vertical, Spacing.compact)
    }

    private func rows(_ page: WatchTicketPage) -> some View {
        ScrollViewReader { proxy in
            ScrollView {
                scrollContent(page)
            }
            .onChange(of: model.navigation.focusRevision) { scrollToFocusedRow(proxy) }
        }
    }

    private func scrollContent(_ page: WatchTicketPage) -> some View {
        LazyVStack(alignment: .leading, spacing: Spacing.none) {
            listRows(page)
            if page.readID == model.tickets.value?.readID, !model.isRefreshingTickets, let cursor = page.next {
                continuation(cursor, pageID: page.readID)
                    .id(cursor.opaqueID)
            }
        }
        .padding(.horizontal, Spacing.section)
        .padding(.vertical, Spacing.small)
    }

    private func continuation(_ cursor: String, pageID: UUID) -> some View {
        HStack {
            if let issue = model.continuationIssue {
                Text(issue.title).foregroundStyle(Color.checklistSecondaryText)
                Button("Retry") { model.loadNextTicketPage(cursor, in: pageID, retry: true) }
            } else {
                ProgressView().controlSize(.small).accessibilityLabel("Loading more tickets")
            }
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, Spacing.control)
        .task(id: pageID) { model.loadNextTicketPage(cursor, in: pageID) }
    }

    @ViewBuilder
    private func listRows(_ page: WatchTicketPage) -> some View {
        let ordinary = filteredOrdinary(page)
        if page.tasks.isEmpty && page.triages.isEmpty {
            Text("No matching tickets").foregroundStyle(Color.checklistSecondaryText)
                .padding(.vertical, Spacing.small)
        }
        ForEach(Array(page.triages.enumerated()), id: \.element.id) { index, row in
            triage(row, page: page, isFirst: index == 0)
        }
        if !page.triages.isEmpty && !ordinary.isEmpty {
            Divider().padding(.top, Spacing.small).padding(.bottom, Spacing.tight)
        }
        ordinaryRows(ordinary, choices: page.facets["epics"] ?? [])
        if model.query.surface != .trash && !activeOnly {
            DisclosureGroup("Past & empty Triages", isExpanded: $showPast) {
                if showPast { WatchPastTriages(model: model, focus: focus) }
            }
            .padding(.top, Spacing.control)
        }
    }

    private func filteredOrdinary(_ page: WatchTicketPage) -> [WatchRow] {
        page.ordinary.filter { !activeOnly || $0.category == "active" }
    }

    @ViewBuilder private func ordinaryRows(_ rows: [WatchRow], choices: [WatchRow]) -> some View {
        switch model.query.grouping {
        case .status: statusRows(rows)
        case .epic: epicRows(rows, choices: choices)
        case .none: ForEach(rows) { ticketButton($0).padding(.vertical, 2) }
        }
    }

    private func statusRows(_ rows: [WatchRow]) -> some View {
        let groups = statusGroups(rows, activeOnly: activeOnly, order: model.query.order)
        return ForEach(groups) { group in
            WatchSectionHeading(
                title: group.title, category: group.category, count: group.rows.count,
                isFirst: group.id == groups.first?.id
            )
            ForEach(group.rows) { ticketButton($0).padding(.vertical, 2) }
        }
    }

    private func epicRows(_ rows: [WatchRow], choices: [WatchRow]) -> some View {
        let sections = WatchEpicSection.group(rows)
        return ForEach(sections) { section in
            WatchSectionHeading(
                title: epicTitle(section, choices: choices), count: section.rows.count,
                isFirst: section.id == sections.first?.id
            )
            ForEach(section.rows) { ticketButton($0).padding(.vertical, 2) }
        }
    }

    private func epicTitle(_ section: WatchEpicSection, choices: [WatchRow]) -> String {
        guard let epic = section.epic else { return "No Epic" }
        let title = choices.first { $0.id == epic }?.title ?? "Unavailable Epic"
        let project = section.rows.first.flatMap(projectName)
        return [title, project].compactMap { $0 }.joined(separator: " · ")
    }

    private func scrollToFocusedRow(_ proxy: ScrollViewProxy) {
        if model.navigation.current == nil, case .row(let row) = model.navigation.focus {
            proxy.scrollTo(row)
        }
    }

    private var activeOnly: Bool { model.query.status == "active" && model.query.surface.status == nil }

    @ViewBuilder
    private func triage(_ row: WatchRow, page: WatchTicketPage, isFirst: Bool) -> some View {
        let target = WatchDestination.triage(row.id)
        let expanded = model.expandedTriages.contains(row.id)
        let members = page.members(in: row).filter { !activeOnly || $0.category == "active" }
        let headerDisplay = WatchTriageHeaderDisplay(
            project: projectName(row), visibleCount: members.count, activeOnly: activeOnly, expanded: expanded
        )
        HStack(spacing: Spacing.control) {
            WatchTriageHeader(row: row, display: headerDisplay) { model.toggle(row.id) }
            if row.value["status_name"].string != nil {
                StatusPill(name: row.status, category: row.category).fixedSize()
            }
            Button("Open Triage", systemImage: "sidebar.right") { model.open(target) }
                .labelStyle(.iconOnly)
                .buttonStyle(.borderless)
                .help("Open Triage")
                .focused(focus, equals: .row(target))
                .padding(.trailing, Spacing.control)
        }
        .id(target)
        .padding(.vertical, Spacing.tight)
        .checklistCard()
        .overlay {
            RoundedRectangle(cornerRadius: Radius.medium)
                .strokeBorder(Color.primary.opacity(expanded ? 0.10 : 0.05), lineWidth: 1)
                .allowsHitTesting(false)
        }
        .padding(.top, isFirst ? Spacing.none : Spacing.small)
        .padding(.bottom, expanded ? Spacing.none : Spacing.compact)

        if expanded {
            triageMembers(members, row: row)
            WatchTriageMemberEndCap()
        }
    }

    @ViewBuilder
    private func triageMembers(_ members: [WatchRow], row: WatchRow) -> some View {
        let groups = statusGroups(members, activeOnly: activeOnly, order: model.query.order)
        if let purpose = row.value.text("purpose") {
            Text(purpose).checklistFont(.callout).textSelection(.enabled)
                .foregroundStyle(Color.checklistSecondaryText)
                .padding(.top, Spacing.small).padding(.bottom, Spacing.tight)
                .watchTriageMemberRule(leading: 34)
        }
        if groups.isEmpty {
            Text(row.value["member_count"].integer == 0 ? "No current tickets" : "No member tickets loaded")
                .checklistFont(.callout).foregroundStyle(Color.checklistSecondaryText)
                .padding(.vertical, Spacing.small)
                .watchTriageMemberRule(leading: 34)
        }
        ForEach(groups) { group in
            WatchTriageStatusHeading(group: group, isFirst: group.id == groups.first?.id)
                .watchTriageMemberRule(leading: 34)
            ForEach(group.rows) {
                ticketButton($0)
                    .padding(.vertical, 2)
                    .watchTriageMemberRule(leading: 24)
            }
        }
    }

    private func ticketButton(_ row: WatchRow) -> some View {
        let target = WatchDestination.ticket(row.id)
        let picked = selection.ids.contains(row.id)
        let highlighted = picked || model.navigation.entries.contains { $0.destination == target }
        return Button { activate(row) } label: {
            rowLabel(row, picked: picked, highlighted: highlighted)
        }
        .buttonStyle(.plain)
        .id(target)
        .focused(focus, equals: .row(target))
        .accessibilityAddTraits(highlighted ? .isSelected : [])
        .onKeyPress(.space, phases: .down) { _ in previewTicket(row) }
        .contextMenu { rowMenu(row, target: target) }
    }

    private func rowLabel(_ row: WatchRow, picked: Bool, highlighted: Bool) -> some View {
        HStack(spacing: Spacing.control) {
            if selection.active { Image(systemName: picked ? "checkmark.square.fill" : "square").accessibilityHidden(true) }
            WatchTicketRow(row: row, project: projectName(row), itemNoun: model.integrationItemNoun(for: row), selected: highlighted)
        }
    }

    @ViewBuilder private func rowMenu(_ row: WatchRow, target: WatchDestination) -> some View {
        Button("Open") { model.open(target) }
        if canPreview(row) { Button("Preview evidence") { preview = row } }
        if let key = row.value["key"].string { Button("Copy Key") { copyKey(key) } }
    }

    private func copyKey(_ key: String) {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(key, forType: .string)
    }

    private func activate(_ row: WatchRow) {
        let flags = NSApp.currentEvent?.modifierFlags ?? []
        if selection.active || flags.contains(.command) || flags.contains(.shift) {
            toggleSelection(row.id, flags.contains(.shift))
        } else {
            model.open(.ticket(row.id))
        }
    }

    private func canPreview(_ row: WatchRow) -> Bool {
        model.status == .current && (row.value["attachment_count"].integer ?? 0) > 0
    }

    private func previewTicket(_ row: WatchRow) -> KeyPress.Result {
        guard !selection.active, canPreview(row) else { return .ignored }
        preview = row
        return .handled
    }

    private func projectName(_ row: WatchRow) -> String? {
        guard model.selectedProject == nil else { return nil }
        return model.projects.value?.first { $0.id.project.opaqueID == row.id.project.opaqueID }?.title
    }
}

@MainActor func visibleTicketRows(_ page: WatchTicketPage, in model: WatchModel) -> [WatchRow] {
    let activeOnly = model.query.status == "active" && model.query.surface.status == nil
    let members = page.triages.filter { model.expandedTriages.contains($0.id) }.flatMap { triage in
        statusGroups(page.members(in: triage), activeOnly: activeOnly, order: model.query.order).flatMap(\.rows)
    }
    let filteredOrdinary = page.ordinary.filter { !activeOnly || $0.category == "active" }
    let ordinary: [WatchRow] = switch model.query.grouping {
    case .status: statusGroups(filteredOrdinary, activeOnly: activeOnly, order: model.query.order).flatMap(\.rows)
    case .epic: WatchEpicSection.group(filteredOrdinary).flatMap(\.rows)
    case .none: filteredOrdinary
    }
    var seen = Set<WatchID>()
    return (members + ordinary).filter { seen.insert($0.id).inserted }
}

private struct WatchEpicSection: Identifiable {
    let epic: WatchID?
    var rows: [WatchRow]
    var id: WatchID? { epic }

    static func group(_ rows: [WatchRow]) -> [Self] {
        var first: [WatchID?: Int] = [:]
        var groups: [Self] = []
        for row in rows {
            let key = row.epic
            if let index = first[key] {
                groups[index].rows.append(row)
            } else {
                first[key] = groups.count
                groups.append(.init(epic: key, rows: [row]))
            }
        }
        return groups
    }
}
