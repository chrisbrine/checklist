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

    @Environment(\.dismiss) private var dismiss
    @State private var selected: String?
    @State private var group = ""
    @State private var catalogue = MediaGroupPager()
    @State private var selectedGroup = MediaGroupPager()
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
            heading("Cards and directions")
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
        }.padding(Spacing.page).frame(minWidth: 850, idealWidth: 1050, minHeight: 560)
            .task { await discoverGroups() }
            .task(id: group) { await resolveGroup(group) }
            .onDisappear(perform: release)
            .sheet(item: $request) { action in
                MediaGroupInspection(api: api, header: header, action: action, changed: changed)
            }
    }

    private var activeRows: [MediaRow] { group.isEmpty ? rows : selectedGroup.rows }
    private var groups: [MediaItemGroup] { MediaGroupList.groups(from: catalogue.rows) }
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
            Button("Done", role: .cancel) { dismiss() }.disabled(loading)
            Button(playback.isEmpty ? "Load group playback" : "Reload group playback", action: load)
                .disabled(loading || activeRows.isEmpty)
            if !playback.isEmpty {
                Button("Unload group", action: release)
            }
            Spacer()
            if header["state"].string == "open" {
                Button("Keep selected…") { choose("accepted") }.keyboardShortcut("k", modifiers: [.command, .shift])
                    .disabled(selected == nil)
                Button("Flag selected…") { choose("needs_look") }.keyboardShortcut("f", modifiers: [.command, .shift])
                    .disabled(selected == nil)
            }
        }
    }

    private var grid: some View {
        LazyVGrid(columns: [GridItem(.adaptive(minimum: 205))], alignment: .leading, spacing: Spacing.control) {
            ForEach(activeRows) { row in card(row) }
        }
    }

    private func card(_ row: MediaRow) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            if let direction = row.record["metadata"].text("direction") {
                Text(direction).checklistFont(.captionStrong)
            }
            Button(row.title) { selected = row.id }.buttonStyle(.link)
                .accessibilityAddTraits(row.id == selected ? .isSelected : [])
            Text(mediaTitle(row.record.text("disposition") ?? "pending")).checklistFont(.caption)
            let suggestions = row.record["agent_suggestion_dispositions"].array.compactMap(\.string)
            if !suggestions.isEmpty {
                Text(suggestions.map(mediaTitle).joined(separator: " · ")).checklistFont(.caption)
            }
            slotPicker(row)
            Button("Inspect and decide…") { request = .init(row: row, disposition: "") }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .checklistCard(padding: Spacing.control)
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
        guard let row = activeRows.first(where: { $0.id == selected }) else { return }
        request = .init(row: row, disposition: disposition)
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

    private func discoverGroups(more: Bool = false) async {
        let declared = Set(header["type_revision"]["schema"]["fields"].array.compactMap { $0["id"].string })
        guard ["character", "animation_label", "direction"].allSatisfy(declared.contains), !readingCatalogue else { return }
        readingCatalogue = true
        defer { readingCatalogue = false }
        do {
            let page = try await groupPage(filter: [:], cursor: more ? catalogue.next : nil)
            try Task.checkCancellation()
            try catalogue.append(page)
        } catch is CancellationError {} catch { issue = ownerIssue(error) }
    }

    private func resolveGroup(_ id: String) async {
        release()
        selected = nil
        selectedGroup = MediaGroupPager()
        readingGroup = false
        slots = [:]
        choices = [:]
        playbackPage = 0
        await readGroup(id)
    }

    private func readGroup(_ id: String, more: Bool = false) async {
        guard !id.isEmpty, let row = groups.first(where: { $0.id == id })?.rows.first else { return }
        readingGroup = true
        defer { if group == id { readingGroup = false } }
        do {
            let filter: [String: WatchValue] = ["metadata": .object(MediaGroupList.address(row))]
            let page = try await groupPage(filter: filter, cursor: more ? selectedGroup.next : nil)
            try Task.checkCancellation()
            if group == id { try selectedGroup.append(page) }
        } catch is CancellationError {} catch { if group == id { issue = ownerIssue(error) } }
    }

    private func groupPage(filter: [String: WatchValue], cursor: String?) async throws -> MediaPage {
        let round = try header.requiredText("id")
        let names = ["character", "animation_label", "direction"]
        let list: WatchValue = .object(["visible_columns": .array(names.map(WatchValue.string))])
        var fields: [String: WatchValue] = [
            "round_id": .string(round), "filter": .object(filter), "list": list, "limit": .integer(100)
        ]
        fields["cursor"] = cursor.map(WatchValue.string)
        return try await MediaPage(api.query("media_item_page", fields), round: round)
    }

    private func release() {
        revision = UUID()
        playback.forEach { $0.discard() }
        playback = []
        playbackIssues = []
    }
}

struct MediaGroupPager {
    private(set) var rows: [MediaRow] = []
    private(set) var next: String?
    private var cursors: Set<String> = []

    mutating func append(_ page: MediaPage) throws {
        var existing = Set(rows.map { $0.id.opaqueID })
        let new = page.rows.filter { existing.insert($0.id.opaqueID).inserted }
        if let cursor = page.next, !cursors.insert(cursor).inserted { throw ClientError.invalidResponse }
        rows += new
        next = page.next
    }
}

struct MediaGroupAction: Identifiable {
    let row: MediaRow
    let disposition: String
    var id: String { row.id }
}

struct MediaGroupInspection: View {
    let api: MediaClient
    let header: WatchValue
    let action: MediaGroupAction
    let changed: () -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var item: WatchValue?
    @State private var issue: String?

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            heading(action.row.title)
            if let issue { MediaError(message: issue) }
            if let item { review(item) } else if issue == nil { ProgressView("Opening item…") }
            Button("Done") { dismiss() }.keyboardShortcut(.cancelAction)
        }
        .padding(Spacing.page).frame(width: 650)
        .task { await load() }
    }

    private func review(_ item: WatchValue) -> some View {
        ScrollView {
            if item["published"].bool == true || header["type_revision"]["schema"]["layout"]["review_in_draft"].bool == true {
                MediaSelectedReview(item: item, round: header, client: api.client,
                                    preferredDisposition: action.disposition, changed: changed)
            } else { MediaRetainedInspection(item: item, client: api.client) }
        }.frame(maxHeight: 460)
    }

    private func load() async {
        do {
            let current = try await api.exact(.item(round: header.requiredText("id"), id: action.row.id))
            guard current["target"]["id"].string.opaqueID == action.row.record["target_id"].string.opaqueID else {
                throw WatchIssue.changed
            }
            item = current
        } catch is CancellationError {} catch { issue = ownerIssue(error) }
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
