import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct MediaGroupReview: View {
    let api: MediaClient
    let header: WatchValue
    let rows: [MediaRow]
    let changed: () -> Void
    var presentation = MediaGroupPresentation.sheet()
    var access = MediaRoundAccess()
    /// The open item of the round. Its card is marked.
    var selected: Binding<MediaRow?> = .constant(nil)
    /// What scrolls with the cards of a round, above and below them.
    var above = AnyView(EmptyView()), below = AnyView(EmptyView())
    /// Off on the simple page of still pictures, until the owner asks for the options.
    var showsControls = true
    var inspect: ((MediaGroupAction) -> Void)? = nil

    @Environment(\.dismiss) private var dismiss
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var group = ""
    @State private var currentGroup: MediaItemGroup?
    @State private var catalogue = MediaGroupPager()
    @State private var selectedGroup = MediaGroupPager()
    @State private var catalogueRead = UUID()
    @State private var groupRead = UUID()
    @State private var readingCatalogue = false
    @State private var readingGroup = false
    @State private var page = TakePage(judge: MediaClient.judge, describe: ownerIssue)
    /// The card that the owner picked here. It is in view already.
    @State private var picked: String?
    /// The waiting take that the page still brings to the top while its card grows.
    @State private var landing: String?
    @State private var issue: String?
    @State private var request: MediaGroupAction?

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            if !embedded { heading("Cards and directions"); tools }
            ScrollViewReader(content: scroll)
        }.padding(embedded ? Spacing.none : Spacing.page)
            .frame(minWidth: embedded ? nil : 850, idealWidth: embedded ? nil : 1050, minHeight: embedded ? nil : 560)
            .task(id: access.refresh) { await discoverGroups() }
            .task(id: MediaGroupRead(criteria: groupCriteria, refresh: access.refresh)) { await readGroup(group) }
            .onChange(of: groupCriteria) { _, _ in resetGroupSelection() }
            .onAppear { page.open(); if reduceMotion { page.paused = true } }
            .onDisappear { page.close() }
            .sheet(item: $request, onDismiss: { MediaRoundDesk.of(api.client, .init(api.project, header["id"].string ?? "")).follow() }) { action in
                MediaGroupInspection(api: api, header: header, action: action, changed: changed, access: access)
            }
    }

    private func scroll(_ reader: ScrollViewProxy) -> some View {
        ScrollView { cards }
            .onGeometryChange(for: CGSize.self) { $0.size } action: { page.room = $0 }
            .onChange(of: selected.wrappedValue?.id, initial: true) { _, id in show(id, in: reader) }
            .onChange(of: activeRows.map(\.id)) { _, _ in show(selected.wrappedValue?.id, in: reader) }
            .onPreferenceChange(MediaCardHeights.self) { _ in if let landing { reader.scrollTo(landing, anchor: .top) } }
            .onReceive(NotificationCenter.default.publisher(for: NSScrollView.willStartLiveScrollNotification)) { _ in landing = nil }
            .task(id: landing) { if (try? await Task.sleep(for: .seconds(3))) != nil { landing = nil } }
    }

    private var cards: some View {
        LazyVStack(alignment: .leading, spacing: Spacing.control) {
            if embedded { above; if showsControls { tools } else if let issue { MediaError(message: issue) } }
            ForEach(activeRows) { row in
                MediaTakeCard(api: api, header: header, row: row, selected: showsControls && row == chosen, access: access,
                              select: { pick(row) }, inspect: { inspect(row, "") }, changed: changed)
                    .environment(\.takePage, page)
                    .background(GeometryReader { card in Color.clear.preference(key: MediaCardHeights.self, value: card.size.height) })
            }
            below
        }
    }

    @ViewBuilder private var tools: some View {
        if !groups.isEmpty { groupPicker }
        pageControls
        controls
        if let issue { MediaError(message: issue) }
    }

    /// Brings the waiting take into view once, and not a card that the owner picked on the page.
    private func show(_ id: String?, in reader: ScrollViewProxy) {
        guard let id, id != picked, activeRows.contains(where: { $0.id == id }) else { return }
        // The simple page starts at its title while its first item still waits.
        if !showsControls, activeRows.first?.record["disposition"].string ?? "pending" == "pending" { return picked = id }
        (picked, landing) = (id, id)
        reader.scrollTo(id, anchor: .top)
    }

    private func pick(_ row: MediaRow) {
        (picked, landing) = (row.id, nil)
        selected.wrappedValue = row
    }

    private var embedded: Bool { if case .cards = presentation { true } else { false } }
    private var groupCriteria: [WatchValue] { [.string(group), presentation.options.filter] }

    private var activeRows: [MediaRow] { group.isEmpty ? rows : selectedGroup.rows }
    private var chosen: MediaRow? { activeRows.first { $0.id.opaqueID == selected.wrappedValue?.id.opaqueID } }
    private var groups: [MediaItemGroup] {
        let refreshed = MediaGroupList.groups(from: catalogue.rows)
        guard let currentGroup, !refreshed.contains(where: { $0.id == currentGroup.id }) else { return refreshed }
        return [currentGroup] + refreshed
    }
    @ViewBuilder private var pageControls: some View {
        if catalogue.next != nil {
            Button("Load more direction groups") { Task { await discoverGroups(more: true) } }.disabled(readingCatalogue)
        }
        if !group.isEmpty, selectedGroup.next != nil {
            Button("Load more items") { Task { await readGroup(group, more: true) } }.disabled(readingGroup)
        }
    }

    private var groupPicker: some View {
        Picker("Direction group", selection: $group) {
            Text("Current list").tag("")
            ForEach(groups) { Text($0.title).tag($0.id) }
        }
    }

    private var controls: some View {
        HStack {
            if !embedded { Button("Done", role: .cancel) { dismiss() } }
            Button(page.paused ? "Play all takes" : "Pause all takes") { page.paused.toggle() }.disabled(activeRows.isEmpty)
            Spacer()
            if allowsQuickDecisions {
                OwnerStepHint(text: chosen == nil ? "Select an item to keep or flag it." : nil)
                Button("Keep selected…") { inspect(chosen, "accepted") }.keyboardShortcut("k", modifiers: [.command, .shift]).disabled(chosen == nil)
                Button("Flag selected…") { inspect(chosen, "needs_look") }.keyboardShortcut("f", modifiers: [.command, .shift]).disabled(chosen == nil)
            }
        }
    }

    private var allowsQuickDecisions: Bool {
        let state = header["state"].string
        let schema = header["type_revision"]["schema"]
        return access.allowsWrites && (state == "open" || (state == "draft" && schema["layout"]["review_in_draft"].bool == true))
    }

    private func inspect(_ row: MediaRow?, _ disposition: String) {
        guard let row else { return }
        pick(row)
        let action = MediaGroupAction(row: row, disposition: disposition, header: header)
        if let inspect { inspect(action) } else { request = action }
    }

}

private extension MediaGroupReview {
    private func discoverGroups(more: Bool = false) async {
        let declared = Set(header["type_revision"]["schema"]["fields"].array.compactMap { $0["id"].string })
        guard ["character", "animation_label", "direction"].allSatisfy(declared.contains),
              !more || !readingCatalogue else { return }
        let read = UUID()
        catalogueRead = read
        readingCatalogue = true
        defer { if catalogueRead == read { readingCatalogue = false } }
        do {
            let page = try await groupPage(filter: [:], cursor: more ? catalogue.next : nil)
            try Task.checkCancellation()
            guard catalogueRead == read else { return }
            try catalogue.install(page, append: more)
        } catch is CancellationError {} catch {
            if catalogueRead == read { issue = ownerIssue(error) }
        }
    }

    private func resetGroupSelection() {
        currentGroup = groups.first { $0.id == group }
        selectedGroup = MediaGroupPager()
    }

    private func readGroup(_ id: String, more: Bool = false) async {
        guard !id.isEmpty, let row = groups.first(where: { $0.id == id })?.rows.first,
              !more || !readingGroup else { return }
        let read = UUID()
        groupRead = read
        readingGroup = true
        defer { if groupRead == read { readingGroup = false } }
        do {
            let filter = try await scopedFilter(row)
            let cursor = more ? selectedGroup.cursor(for: filter) : nil
            let page = try await groupPage(filter: filter.fields, cursor: cursor)
            let current = try await scopedFilter(row)
            try Task.checkCancellation()
            guard groupRead == read, group == id else { return }
            guard current == filter else { throw WatchIssue.changed }
            if selectedGroup.filter != filter { resetGroupSelection() }
            try selectedGroup.install(page, append: cursor != nil, filter: filter)
            issue = nil
        } catch is CancellationError {} catch {
            if groupRead == read, group == id {
                resetGroupSelection()
                issue = ownerIssue(error)
            }
        }
    }

    private func scopedFilter(_ row: MediaRow) async throws -> WatchValue {
        try await presentation.options.scopedFilter(api: api, round: header.requiredText("id"), drafts: MediaRoundDesk.notes,
                                                    metadata: MediaGroupList.address(row))
    }

    private func groupPage(filter: [String: WatchValue], cursor: String?) async throws -> MediaPage {
        let round = try header.requiredText("id")
        let names = MediaRoundPresentation.columns(header["type_revision"]["schema"])
        let list: WatchValue = .object(["visible_columns": .array(names.map(WatchValue.string))])
        var fields: [String: WatchValue] = [
            "round_id": .string(round), "filter": .object(filter), "list": list, "limit": .integer(100)
        ]
        fields["cursor"] = cursor.map(WatchValue.string)
        return try await MediaPage(api.query("media_item_page", fields), round: round)
    }
}

private struct MediaCardHeights: PreferenceKey {
    static let defaultValue: CGFloat = 0
    static func reduce(value: inout CGFloat, nextValue: () -> CGFloat) { value += nextValue() }
}

private struct MediaGroupRead: Equatable {
    let criteria: [WatchValue]
    let refresh: UUID?
}

enum MediaGroupPresentation {
    case sheet(MediaListOptions = .init()), cards(MediaListOptions)

    var options: MediaListOptions {
        switch self { case .sheet(let options), .cards(let options): options }
    }
}

struct MediaGroupPager {
    private(set) var rows: [MediaRow] = []
    private(set) var next: String?
    private(set) var filter: WatchValue?
    private var cursors: Set<String> = []

    func cursor(for filter: WatchValue) -> String? { self.filter == filter ? next : nil }

    mutating func install(_ page: MediaPage, append: Bool, filter: WatchValue? = nil) throws {
        var updated = append ? self : Self()
        try updated.append(page)
        updated.filter = filter
        self = updated
    }

    mutating func append(_ page: MediaPage) throws {
        var existing = Set(rows.map { $0.id.opaqueID })
        let new = page.rows.filter { existing.insert($0.id.opaqueID).inserted }
        if let cursor = page.next, !cursors.insert(cursor).inserted { throw ClientError.invalidResponse }
        rows += new
        next = page.next
    }
}

private enum MediaGroupList {
    static func address(_ row: MediaRow) -> [String: WatchValue] {
        row.record["metadata"].fields.filter { ["character", "animation_label"].contains($0.key) }
    }

    static func groups(from rows: [MediaRow]) -> [MediaItemGroup] {
        var seen = Set<String>()
        return rows.compactMap { row in
            let metadata = address(row)
            guard let character = metadata["character"]?.display, let action = metadata["animation_label"]?.display
                else { return nil }
            let key = mediaJSON(.array([.string(character), .string(action)]))
            return seen.insert(key).inserted ? .init(id: key, title: "\(character) · \(action)", rows: [row]) : nil
        }
    }
}
