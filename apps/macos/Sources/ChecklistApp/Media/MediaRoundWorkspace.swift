import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct MediaRoundWorkspace: View {
    let api: MediaClient
    let roundID: String
    let openTicket: (WatchID) -> Void
    let changed: (MediaRoundState?) -> Void

    @State private var header: WatchValue?
    @State private var issue: String?
    @State private var refresh = UUID()
    @State private var selected: MediaRow?
    @State private var sheet: MediaRoundSheet?
    @State private var listing = MediaListOptions()
    @State private var page = MediaItemsModel()

    var body: some View {
        Group {
            if let header {
                round(header)
            } else if let issue {
                MediaError(message: issue)
            } else {
                ProgressView("Opening round…")
            }
        }
        .task(id: refresh) { await loadRound() }
        .sheet(item: $sheet) { if let header { present($0, header: header) } }
    }

    private func round(_ header: WatchValue) -> some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            toolbar(header)
            if let issue { MediaError(message: issue) }
            HSplitView {
                MediaItemList(model: page, options: $listing, selected: $selected,
                              fields: header["type_revision"]["schema"]["fields"].array,
                              loadMore: { await loadItems(more: true) })
                    .frame(minWidth: 185, idealWidth: 225)
                comparison(header).frame(minWidth: 265, maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .task(id: listing) { await loadItems() }
        .onChange(of: listing) { _, value in
            selected = nil
            if let key = optionsKey(header), let data = try? JSONEncoder().encode(value) {
                UserDefaults.standard.set(data, forKey: key)
            }
        }
    }

    private func toolbar(_ header: WatchValue) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            HStack {
                Text(header.text("title") ?? "Media round").checklistFont(.sectionTitle).lineLimit(2)
                Spacer()
                Button("Refresh round", systemImage: "arrow.clockwise", action: reload)
                    .labelStyle(.iconOnly).help("Refresh round")
                Menu("Actions") { actions(header) }
            }
            roundStatus(header)
        }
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
            MediaItemDetail(api: api, header: header, row: selected, openTicket: openTicket, changed: reload)
                .id("\(selected.id):\(selected.record["target_id"].string ?? ""):\(selected.record["revision"].integer ?? 0)")
        } else {
            ContentUnavailableView("Choose an item", systemImage: "photo.on.rectangle")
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
            MediaGroupReview(api: api, header: header, rows: page.rows, changed: reload)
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

    private func finishSheet(state: MediaRoundState? = nil) {
        sheet = nil
        reload()
        changed(state)
    }

    private func reload() {
        refresh = UUID()
        Task { await loadItems() }
    }

    private func loadRound() async {
        do {
            let exact = try await api.exact(.roundHeader(roundID))
            try Task.checkCancellation()
            if header == nil { restoreOptions(exact) }
            header = exact
            issue = nil
        } catch is CancellationError {} catch {
            if !Task.isCancelled { header = nil; issue = ownerIssue(error) }
        }
    }

    private func optionsKey(_ header: WatchValue) -> String? {
        header["type_id"].string.map { "media-list:\(api.project):\($0)" }
    }

    private func restoreOptions(_ header: WatchValue) {
        guard let key = optionsKey(header), let data = UserDefaults.standard.data(forKey: key),
              let saved = try? JSONDecoder().decode(MediaListOptions.self, from: data) else { return }
        let fieldIDs = Set(header["type_revision"]["schema"]["fields"].array.compactMap { $0["id"].string })
        listing = saved.validated(fields: fieldIDs)
    }

    private func loadItems(more: Bool = false) async {
        await page.load(api: api, round: roundID, options: listing, more: more)
        guard !Task.isCancelled, !more else { return }
        if let prior = selected { selected = page.rows.first { $0.id.opaqueID == prior.id.opaqueID } }
    }
}

enum MediaRoundSheet: String, Identifiable {
    case item, link, intake, publication, bulk, cancel, close, group, archive, send, rework, successor, delete

    var id: String { rawValue }
}
