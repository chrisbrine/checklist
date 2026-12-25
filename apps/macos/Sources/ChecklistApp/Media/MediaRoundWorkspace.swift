import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct MediaRoundWorkspace: View {
    @Environment(\.mediaHeader) private var controls
    let api: MediaClient
    let roundID: String
    let openTicket: (WatchID) -> Void
    let changed: (MediaRoundState?) -> Void
    var access = MediaRoundAccess()
    /// The waiting take that opened this round. It stays the same for the visit, also after its decision.
    @State var take: String?

    @State private var header: WatchValue?
    @State private var issue: String?
    @State private var pendingNotice: String?
    @State private var unavailable = false
    @State private var refresh = UUID()
    @State private var materialRefresh = UUID()
    @State private var desk: MediaRoundDesk? // Kept for the visit, also while every card is out of view.
    @State private var selected: MediaRow?
    @State private var chosen: String?
    @State private var sheet: MediaRoundSheet?
    @State private var inspection: MediaGroupAction?
    @State private var listing = MediaListOptions()
    /// Where the list options are saved. Known once this visit has restored them, which happens only once.
    @State private var optionsKey: String?
    @State private var page = MediaItemsModel()
    @State private var comparing = false
    /// The simple page of still pictures shows its pickers and settings only when the owner asks.
    @State private var showsOptions = false
    /// The saved options whose filter hides the take. They stay saved, and this visit shows every item.
    @State private var setAside: MediaListOptions?
    @State private var checkedFilter = false

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            VStack(alignment: .leading, spacing: Spacing.control) {
                if let header { round(header) } else { controls; waiting }
            }
            .preference(key: CurrentMediaTake.self, value: chosen ?? selected?.id ?? take)
            .task(id: [access.refresh, refresh]) { await loadRound() }
            .sheet(item: $sheet) { option in if let header, access.allows(option) { present(option, header: header) } }
        }
        .sheet(item: $inspection, onDismiss: { desk?.follow() }) { action in
            if let sheetHeader = action.header ?? header {
                MediaGroupInspection(api: api, header: sheetHeader, action: action, changed: reload, access: materialAccess)
            }
        }
    }

    @ViewBuilder private var waiting: some View {
        if let issue { MediaError(message: issue) }
        else if unavailable {
            if let pendingNotice { OwnerIssueBanner(pendingNotice) }
            ContentUnavailableView("Round unavailable", systemImage: "photo.on.rectangle")
        } else { ProgressView("Opening round…") }
    }

    /// The card page scrolls everything above the cards away, so that a take and its decision fit on the screen.
    @ViewBuilder private func top(_ header: WatchValue) -> some View {
        if presentation(header) == .pictures { heading(header) }
        controls.environment(\.hidesMediaPickers, isSimple(header)).environment(\.mediaRound, roundID)
        if !isSimple(header) { toolbar(header) }
        if presentation(header) == .pictures, options(header).hasFilter { MediaFilteredNotice { listing = listing.filtered(like: .init()) } }
        if let setAside { MediaFilterNotice { listing = listing.filtered(like: setAside) } }
    }

    private func round(_ header: WatchValue) -> some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            if presentation(header).showsCards, !comparing { cards(header) }
            else { top(header); itemComparison(header) }
        }
        .task(id: MediaRoundItemsRead(options: options(header), observation: materialRefresh)) { await loadItems() }
        .onChange(of: listing) { old, value in
            selected = nil
            if value.filter != old.filter { checkedFilter = true }
            if value.hasFilter { setAside = nil }
            let saved = setAside.map(value.filtered) ?? value
            if let optionsKey, let data = try? JSONEncoder().encode(saved) { UserDefaults.standard.set(data, forKey: optionsKey) }
        }
    }

    private func presentation(_ header: WatchValue) -> MediaRoundPresentation { .init(schema: header["type_revision"]["schema"]) }

    private func isSimple(_ header: WatchValue) -> Bool { presentation(header) == .pictures && !showsOptions && !comparing }

    /// The simple page shows every item. Filters belong to the options.
    private func options(_ header: WatchValue) -> MediaListOptions { isSimple(header) ? listing.filtered(like: .init()) : listing }

    /// All that the owner needs above still pictures: what the review is about and the way to everything else.
    private func heading(_ header: WatchValue) -> some View {
        HStack(alignment: .firstTextBaseline) {
            if isSimple(header) { Text(header.text("title") ?? "Media round").checklistFont(.sectionTitle).lineLimit(2) }
            Spacer()
            if !comparing { Button(showsOptions ? "Hide options" : "Options") { showsOptions.toggle() }.buttonStyle(.link) }
        }
    }

    /// Why a round shows nothing. An agent creates a round first and adds its files a moment later.
    private func emptyNotice(_ header: WatchValue) -> String? {
        guard page.isEmpty else { return nil }
        if options(header).hasFilter { return "No item matches this filter" }
        return header["state"].string == "draft" ? "Nothing to review yet. The agent is still adding files" : "This review has no items"
    }

    private func itemComparison(_ header: WatchValue) -> some View {
        HSplitView {
            MediaItemList(model: page, options: $listing, selected: selection,
                          fields: header["type_revision"]["schema"]["fields"].array,
                          loadMore: { await loadItems(more: true) })
                .frame(minWidth: 185, idealWidth: 225)
            comparison(header).frame(minWidth: 250, maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    private func cards(_ header: WatchValue) -> some View {
        let above = VStack(alignment: .leading, spacing: Spacing.control) {
            top(header)
            if !isSimple(header) { dispositionPicker }
            if let issue = page.issue { MediaError(message: issue) }
            if let notice = emptyNotice(header) { ContentUnavailableView(notice, systemImage: "photo.on.rectangle").frame(maxWidth: .infinity) }
        }
        return MediaGroupReview(api: api, header: header, rows: page.rows, changed: reload, presentation: .cards(options(header)),
                                access: materialAccess, selected: selection, above: AnyView(above), below: AnyView(more),
                                showsControls: !isSimple(header), inspect: { inspection = $0 })
            .accessibilityIdentifier("media-simple-review")
    }

    @ViewBuilder private var more: some View {
        if page.next != nil { Button("Load more items", action: loadMore).disabled(page.loading) }
    }

    private var dispositionPicker: some View {
        Picker("Disposition", selection: $listing.disposition) {
            Text("All items").tag("")
            ForEach(MediaDisposition.allCases) { Text(mediaTitle($0.id)).tag($0.id) }
        }.fixedSize()
    }

    private func loadMore() { Task { await loadItems(more: true) } }
    /// The open item, the same one in every layout.
    private var selection: Binding<MediaRow?> { Binding { selected } set: { selected = $0; chosen = $0?.id ?? chosen } }
    private var materialAccess: MediaRoundAccess { .init(refresh: materialRefresh, historyOnly: access.historyOnly) }
    private func toolbar(_ header: WatchValue) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) { roundHeading(header); roundStatus(header) }
    }

    private func roundHeading(_ header: WatchValue) -> some View {
        HStack {
            Text(header.text("title") ?? "Media round").checklistFont(.sectionTitle).lineLimit(2)
            Spacer()
            if presentation(header).showsCards {
                Button(comparing ? "Back to cards" : "Item comparison") { comparing.toggle() }
            }
            Button("Refresh round", systemImage: "arrow.clockwise", action: reload)
                .labelStyle(.iconOnly).help("Refresh round")
            roundControls(header)
        }
    }

    @ViewBuilder private func roundControls(_ header: WatchValue) -> some View {
        if access.allowsWrites { Menu("Actions") { actions(header) } }
        else { Button("Cards and directions…") { sheet = .group } }
    }

    private func roundStatus(_ header: WatchValue) -> some View {
        HStack {
            Text(mediaTitle(header.text("state") ?? "")).foregroundStyle(.secondary)
            if let task = header["task"]["id"].string {
                Button(header["task"].text("key", "title") ?? "Open ticket") {
                    openTicket(WatchID(api.project, task))
                }.buttonStyle(.link)
            }
        }.checklistFont(.caption)
    }

    @ViewBuilder private func actions(_ header: WatchValue) -> some View {
        let current = header["state"].string
        if current == "draft" {
            Button("New item…") { sheet = .item }
            Button("Intake…") { sheet = .intake }
            Button("Preview publication…") { sheet = .publication }
        }
        if current == "draft" || current == "open" {
            Button("Link round ticket…") { sheet = .link }
            Button("Cancel round…") { sheet = .cancel }
        }
        if current == "open" {
            Button("Cards and directions…") { sheet = .group }
            Button("Group decisions…") { sheet = .bulk }
            Button("Create rework tickets…") { sheet = .rework }
            Button("Close round…") { sheet = .close }
        }
        if current == "open" || current == "closed" {
            Button("Create successor…") { sheet = .successor }
            Button("Send result to linked tickets…") { sheet = .send }
        }
        if current == "closed" || current == "canceled" {
            Button("Archive round…") { sheet = .archive }
        }
        if ["closed", "canceled", "archived"].contains(current ?? "") {
            Button("Delete round…", role: .destructive) { sheet = .delete }
        }
    }

    @ViewBuilder private func comparison(_ header: WatchValue) -> some View {
        if let selected {
            MediaItemDetail(api: api, header: header, row: selected, openTicket: openTicket, changed: reload,
                            access: materialAccess)
                .id("\(selected.id):\(selected.record["target_id"].string ?? "")")
        } else {
            ContentUnavailableView(emptyNotice(header) ?? "Choose an item", systemImage: "photo.on.rectangle")
        }
    }

    @ViewBuilder private func present(_ option: MediaRoundSheet, header: WatchValue) -> some View {
        switch option {
        case .item:
            MediaNamedRecordEditor(api: api, title: "New draft item", method: "media_item_create",
                                   subject: roundID, fields: ["round_id": .string(roundID)]) { _ in finishSheet() }
        case .link:
            MediaTicketLink(api: api, target: .round(header)) { finishSheet() }
        case .publication:
            MediaPublicationSheet(api: api, round: roundID) { finishSheet(state: .open) }
        case .intake:
            MediaIntakeView(api: api, header: header, initialIntakeID: activeIntake(header)) { finishSheet() }
        case .group:
            MediaGroupReview(api: api, header: header, rows: page.rows, changed: reload,
                             presentation: .sheet(listing), access: materialAccess, selected: selection)
        case .bulk:
            MediaBulkView(api: api, header: header, rows: page.rows, options: listing) { finishSheet() }
        case .rework:
            MediaReworkView(api: api, header: header, rows: page.rows) { finishSheet() }
        case .successor:
            MediaSuccessorView(api: api, header: header, rows: page.rows) { finishSheet() }
        case .cancel, .delete:
            reasonSheet(option, header: header)
        case .close, .archive, .send:
            MediaRoundCommandView(api: api, header: header, option: option) {
                finishSheet(state: option == .send ? nil : option == .close ? .closed : .archived)
            }
        }
    }

    private func activeIntake(_ header: WatchValue) -> String? {
        header["intakes"].array.last(where: { ["preview", "partial", "capturing"].contains($0.text("state") ?? "") })?["id"].string
    }

    private func reasonSheet(_ option: MediaRoundSheet, header: WatchValue) -> some View {
        MediaRoundReasonView(api: api, header: header, deleting: option == .delete) {
            finishSheet(state: option == .cancel ? .canceled : nil)
        }
    }

    private func finishSheet(state: MediaRoundState? = nil) { sheet = nil; reload(); changed(state) }
    private func reload() { refresh = UUID() }
}

private extension MediaRoundWorkspace {
    func loadRound() async {
        do {
            let exact = try await api.roundHeader(roundID)?.value
            try Task.checkCancellation()
            if let exact {
                restoreOptions(exact)
                MediaDecisionIssue.clearExpiredRoundNotice(project: api.project, roundID: roundID, client: api.client)
                (header, materialRefresh) = (exact, UUID())
                desk = MediaRoundDesk.of(api.client, .init(api.project, roundID)).follow()
                (unavailable, issue, pendingNotice) = (false, nil, nil)
            } else {
                let notice = await OwnerResult.reconcileMissingRound(project: api.project, roundID: roundID, using: api.client)
                try Task.checkCancellation()
                (header, unavailable, issue, pendingNotice) = (nil, true, nil, notice ?? pendingNotice)
            }
        } catch is CancellationError {} catch { if !Task.isCancelled { (header, issue, pendingNotice) = (nil, ownerIssue(error), nil) } }
    }

    /// The header can go and come back during a visit. The saved options must not replace the visit's own then.
    func restoreOptions(_ header: WatchValue) {
        guard optionsKey == nil, let type = header["type_id"].string else { return }
        let key = "media-list:\(api.project):\(type)"
        optionsKey = key
        let fieldIDs = Set(header["type_revision"]["schema"]["fields"].array.compactMap { $0["id"].string })
        if let data = UserDefaults.standard.data(forKey: key), let saved = try? JSONDecoder().decode(MediaListOptions.self, from: data) {
            listing = saved.validated(fields: fieldIDs)
        }
    }

    func loadItems(more: Bool = false) async {
        let schema = header?["type_revision"]["schema"] ?? .null, listing = header.map(options) ?? listing
        let shown = MediaRoundPresentation(schema: schema)
        var options = shown == .cards ? listing.includingColumns(MediaRoundPresentation.columns(schema)) : listing
        // Pictures of one subject share the start of their title, so this order puts them next to each other.
        if shown == .pictures, options.sort.isEmpty { options.sort = MediaSort.title.rawValue }
        guard await page.load(api: api, round: roundID, options: options, more: more, drafts: MediaRoundDesk.notes) else { return }
        if !more, !checkedFilter, let take {
            let hidden = await page.hides(take, api: api, round: roundID)
            guard !Task.isCancelled else { return }
            checkedFilter = true
            if hidden { return setFilterAside() }
        }
        guard !Task.isCancelled, let shown = chosen ?? take else { return }
        selected = page.rows.first { $0.id.opaqueID == shown.opaqueID } ?? selected
    }

    func setFilterAside() { setAside = listing; listing = listing.filtered(like: .init()) }
}

private struct MediaRoundItemsRead: Equatable {
    let options: MediaListOptions
    let observation: UUID
}
