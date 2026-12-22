import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI
import UniformTypeIdentifiers

struct MediaGroupReview: View {
    let api: MediaClient
    let header: WatchValue
    let rows: [MediaRow]
    let changed: () -> Void
    var presentation = MediaGroupPresentation.sheet()
    var access = MediaRoundAccess()
    /// The item that the round shows now. The cards mark it until the owner chooses another one.
    var current: Binding<String?> = .constant(nil)

    @Environment(\.dismiss) private var dismiss
    @Environment(\.mediaDecisionDrafts) private var drafts
    @State private var selected: String?
    @State private var group = ""
    @State private var currentGroup: MediaItemGroup?
    @State private var catalogue = MediaGroupPager()
    @State private var selectedGroup = MediaGroupPager()
    @State private var catalogueRead = UUID()
    @State private var groupRead = UUID()
    @State private var readingCatalogue = false
    @State private var readingGroup = false
    @State private var slots: [OpaqueID: [MediaPlaybackOriginal]] = [:]
    @State private var choices: [OpaqueID: MediaPlaybackOriginal] = [:]
    @State private var playbackPage = 0
    @State private var playback: [EvidenceFile] = []
    @State private var playbackIssues: [String] = []
    @State private var issue: String?
    @State private var loading = false
    @State private var revision = UUID()
    @State private var request: MediaGroupAction?

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            if !embedded { heading("Cards and directions") }
            if !groups.isEmpty { groupPicker }
            pageControls
            controls
            if let issue { MediaError(message: issue) }
            ScrollView {
                VStack(alignment: .leading, spacing: Spacing.control) {
                    grid
                    player
                }
            }
        }.padding(embedded ? Spacing.none : Spacing.page)
            .frame(minWidth: embedded ? nil : 850, idealWidth: embedded ? nil : 1050, minHeight: embedded ? nil : 560)
            .task(id: access.refresh) { await discoverGroups() }
            .task(id: MediaGroupRead(criteria: groupCriteria, refresh: access.refresh)) { await readGroup(group) }
            .onChange(of: groupCriteria) { _, _ in resetGroupSelection() }
            .onChange(of: access.refresh) { _, _ in release() }
            .onDisappear(perform: release)
            .sheet(item: $request) { action in
                MediaGroupInspection(api: api, header: header, action: action, changed: changed, access: access)
            }
    }

    private var embedded: Bool { if case .cards = presentation { true } else { false } }
    private var groupCriteria: [WatchValue] { [.string(group), presentation.options.filter] }

    private var activeRows: [MediaRow] { group.isEmpty ? rows : selectedGroup.rows }
    private var chosen: MediaRow? { activeRows.first { $0.id.opaqueID == (selected ?? current.wrappedValue).opaqueID } }
    private var groups: [MediaItemGroup] {
        let refreshed = MediaGroupList.groups(from: catalogue.rows)
        guard let currentGroup, !refreshed.contains(where: { $0.id == currentGroup.id }) else { return refreshed }
        return [currentGroup] + refreshed
    }
    private var playbackRows: ArraySlice<MediaRow> {
        activeRows.dropFirst(playbackPage * MediaPlaybackBudget.group.takes).prefix(MediaPlaybackBudget.group.takes)
    }

    @ViewBuilder private var pageControls: some View {
        if catalogue.next != nil {
            Button("Load more direction groups") { Task { await discoverGroups(more: true) } }.disabled(readingCatalogue)
        }
        if !group.isEmpty, selectedGroup.next != nil {
            Button("Load more items") { Task { await readGroup(group, more: true) } }.disabled(readingGroup)
        }
        if activeRows.count > MediaPlaybackBudget.group.takes { playbackPages }
    }

    private var playbackPages: some View {
        Stepper(value: $playbackPage, in: 0...max(0, (activeRows.count - 1) / MediaPlaybackBudget.group.takes)) {
            Text("Playback items \(playbackPage * MediaPlaybackBudget.group.takes + 1)–\(playbackPage * MediaPlaybackBudget.group.takes + playbackRows.count)")
        }
        .onChange(of: playbackPage) { release() }
        .disabled(loading)
    }

    private var groupPicker: some View {
        Picker("Direction group", selection: $group) {
            Text("Current list").tag("")
            ForEach(groups) { Text($0.title).tag($0.id) }
        }.disabled(loading)
    }

    private var controls: some View {
        HStack {
            if !embedded { Button("Done", role: .cancel) { dismiss() }.disabled(loading) }
            Button(playback.isEmpty ? "Load group playback" : "Reload group playback", action: load)
                .disabled(loading || activeRows.isEmpty)
            if !playback.isEmpty { Button("Unload group", action: release) }
            Spacer()
            if allowsQuickDecisions {
                OwnerStepHint(text: chosen == nil ? "Select an item to keep or flag it." : nil)
                Button("Keep selected…") { choose("accepted") }.keyboardShortcut("k", modifiers: [.command, .shift]).disabled(chosen == nil)
                Button("Flag selected…") { choose("needs_look") }.keyboardShortcut("f", modifiers: [.command, .shift]).disabled(chosen == nil)
            }
        }
    }

    private var allowsQuickDecisions: Bool {
        let state = header["state"].string
        let schema = header["type_revision"]["schema"]
        return access.allowsWrites && (state == "open" || (state == "draft" && schema["layout"]["review_in_draft"].bool == true))
    }

    private var grid: some View {
        LazyVGrid(columns: [GridItem(.adaptive(minimum: 205))], alignment: .leading, spacing: Spacing.control) {
            ForEach(activeRows) { row in card(row) }
        }
    }

    private func card(_ row: MediaRow) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            if !embedded, let direction = row.record["metadata"].text("direction") {
                Text(direction).checklistFont(.captionStrong)
            }
            Button(embedded ? MediaTakeTitle.make(row) : row.title) { selected = row.id; current.wrappedValue = row.id }
                .buttonStyle(.link).accessibilityAddTraits(row == chosen ? .isSelected : [])
            MediaCardState(row: row, selected: row == chosen)
            let suggestions = row.record["agent_suggestion_dispositions"].array.compactMap(\.string)
            if !suggestions.isEmpty {
                Text(suggestions.map(mediaTitle).joined(separator: " · ")).checklistFont(.caption)
            }
            slotPicker(row)
            Button(access.allowsWrites ? "Inspect and decide…" : "Inspect original…") {
                request = .init(row: row, disposition: "")
            }
            if embedded, allowsQuickDecisions { quickActions(row) }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .checklistCard(padding: Spacing.control)
    }

    private func quickActions(_ row: MediaRow) -> some View {
        Menu("Decide") {
            Button("Accept…") { request = .init(row: row, disposition: "accepted") }
            Button("Request changes…") { request = .init(row: row, disposition: "changes_requested") }
            Button("Needs look…") { request = .init(row: row, disposition: "needs_look") }
        }
    }

    @ViewBuilder private func slotPicker(_ row: MediaRow) -> some View {
        let id = row.id.opaqueID
        if let options = slots[id], let first = options.first, options.count > 1 {
            Picker("Playback original", selection: Binding(get: { choices[id] ?? first }, set: { option in
                choices[id] = option
                release()
            })) {
                ForEach(options) { Text($0.name).tag($0) }
            }
            .disabled(loading)
        }
    }

    @ViewBuilder private var player: some View {
        if loading { ProgressView("Verifying group originals…") }
        if !playbackIssues.isEmpty { Text(playbackIssues.joined(separator: "\n")).checklistFont(.caption) }
        if !playback.isEmpty, !loading {
            MediaPlayback(urls: playback.map(\.url), limit: MediaPlaybackBudget.group).id(revision)
        }
    }

    private func choose(_ disposition: String) {
        if let chosen { request = .init(row: chosen, disposition: disposition) }
    }

    private func load() {
        release()
        revision = UUID()
        Task { await loadGroup() }
    }

    private func loadGroup() async {
        loading = true
        issue = nil
        defer { loading = false }
        let generation = revision
        do {
            let round = try header.requiredText("id")
            for row in playbackRows {
                await prepare(row, round: round, generation: generation)
            }
        } catch { issue = ownerIssue(error) }
    }

    private func prepare(_ row: MediaRow, round: String, generation: UUID) async {
        guard revision == generation else { return }
        do {
            let item = try await checked(row, round: round)
            let options = try MediaRetainedInspection.playbackOriginals(for: item).filter { supportsPlayback($0.name) }
            guard revision == generation else { return }
            let id = row.id.opaqueID
            slots[id] = options
            if let option = try playbackOriginal(id, options: options) {
                let exact = try await option.read(using: api.client)
                guard revision == generation, !Task.isCancelled else { exact.discard(); return }
                playback.append(exact)
            } else {
                playbackIssues.append("\(row.title) has no playable original.")
            }
        } catch {
            if revision == generation { playbackIssues.append("\(row.title) · \(ownerIssue(error))") }
        }
    }

    private func playbackOriginal(_ id: OpaqueID, options: [MediaPlaybackOriginal]) throws -> MediaPlaybackOriginal? {
        guard let choice = choices[id] else { return options.first }
        guard options.contains(choice) else {
            choices[id] = nil
            throw WatchIssue.changed
        }
        return choice
    }

    private func checked(_ row: MediaRow, round: String) async throws -> WatchValue {
        let item = try await api.exact(.item(round: round, id: row.id))
        guard item["target"]["id"].string.opaqueID == row.record["target_id"].string.opaqueID else {
            throw WatchIssue.changed
        }
        return item
    }

    private func supportsPlayback(_ name: String) -> Bool {
        let extensionName = (name as NSString).pathExtension
        guard let type = UTType(filenameExtension: extensionName) else { return false }
        return type.conforms(to: .movie) || type.conforms(to: .audio)
    }

    private func release() {
        revision = UUID()
        playback.forEach { $0.discard() }
        playback = []
        playbackIssues = []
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
        release()
        selected = nil
        currentGroup = groups.first { $0.id == group }
        selectedGroup = MediaGroupPager()
        slots = [:]
        choices = [:]
        playbackPage = 0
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
        try await presentation.options.scopedFilter(api: api, round: header.requiredText("id"), drafts: drafts?.read,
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
