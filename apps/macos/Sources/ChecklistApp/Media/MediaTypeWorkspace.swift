import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct MediaTypeWorkspace: View {
    let api: MediaClient
    let typeID: String
    let refresh: UUID
    let openTicket: (WatchID) -> Void
    let changedType: () -> Void

    @State private var type: WatchValue?
    @State private var issue: String?
    @State private var revision = UUID()
    @State private var state: MediaRoundState = .draft
    @State private var rows: [MediaRow] = []
    @State private var roundID: String?
    @State private var transferredState: MediaRoundState?
    @State private var nextOffset: Int64?
    @State private var loading = false
    @State private var sheet: MediaTypeSheet?
    @State private var command: MediaCommand?

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            if let type { toolbar(type) }
            if let issue { MediaError(message: issue) }
            HSplitView {
                roundList.frame(minWidth: 180, idealWidth: 218, maxWidth: 310)
                roundDetail.frame(minWidth: 425)
            }
        }
        .padding(.leading, Spacing.control)
        .task(id: [refresh, revision]) { await loadType() }
        .task(id: "\(state.rawValue):\(refresh):\(revision)") { await loadRounds() }
        .onChange(of: state, changeState)
        .sheet(item: $sheet) { present($0) }
        .sheet(isPresented: Binding(get: { command != nil }, set: { if !$0 { command = nil } })) {
            if let command {
                MediaCommandDialog(api: api, command: command) { _ in
                    self.command = nil
                    revision = UUID()
                    changedType()
                }
            }
        }
    }

    private func toolbar(_ type: WatchValue) -> some View {
        HStack {
            Text(type.text("title") ?? "Review type").checklistFont(.title).lineLimit(1)
            Spacer()
            if type["enabled"].bool == true {
                Button("New round…") { sheet = .round }
            }
            Menu("Review type") { typeActions(type) }
        }
    }

    @ViewBuilder private func typeActions(_ type: WatchValue) -> some View {
        if type["state"].string != "retired" {
            Button("Edit definition…") { sheet = .edit }
            if type["draft_revision_id"].string.opaqueID != type["adopted_revision_id"].string.opaqueID {
                Button("Review and adopt…") { sheet = .adopt }
            }
            Button("Retire…") { configureRetirement(type, restore: false) }
        } else {
            Button("Restore…") { configureRetirement(type, restore: true) }
        }
    }

    private var roundList: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Picker("Round status", selection: $state) {
                ForEach(MediaRoundState.allCases) { Text(mediaTitle($0.rawValue)).tag($0) }
            }
            List(selection: $roundID) {
                ForEach(rows) { row in
                    Text(row.title).lineLimit(2).tag(row.id)
                }
            }
            .listStyle(.sidebar)
            .overlay { if rows.isEmpty { roundPlaceholder } }
            if let nextOffset {
                Button("Load more rounds") { loadMore(nextOffset) }
                    .disabled(loading)
            }
        }
    }

    private func loadMore(_ offset: Int64) { Task { await loadRounds(offset: offset) } }

    @ViewBuilder private var roundPlaceholder: some View {
        if loading { ProgressView().controlSize(.small) }
        else if issue == nil { Text("No \(state.rawValue) rounds").foregroundStyle(.secondary) }
    }

    @ViewBuilder private var roundDetail: some View {
        if let roundID {
            MediaRoundWorkspace(api: api, roundID: roundID, openTicket: openTicket, changed: roundChanged)
            .id(roundID)
        } else {
            ContentUnavailableView("Choose a round", systemImage: "rectangle.stack")
        }
    }

    @ViewBuilder private func present(_ mode: MediaTypeSheet) -> some View {
        switch mode {
        case .round:
            MediaCreateRound(api: api, typeID: typeID) { id in
                roundChanged(.draft)
                roundID = id
                sheet = nil
            }
        case .edit:
            if let type {
                MediaTypeEditor(api: api, existing: type) { _ in revision = UUID(); sheet = nil; changedType() }
            }
        case .adopt:
            if let type {
                MediaTypeAdoption(api: api, type: type) { revision = UUID(); sheet = nil; changedType() }
            }
        }
    }

    private func changeState(_ old: MediaRoundState, _ new: MediaRoundState) {
        if transferredState != new { roundID = nil }
        transferredState = nil
    }

    private func roundChanged(_ new: MediaRoundState?) {
        if let new, new != state {
            transferredState = new
            state = new
        }
        revision = UUID()
    }

    private func configureRetirement(_ type: WatchValue, restore: Bool) {
        guard let expected = type["revision"].integer, expected > 0 else { return }
        command = MediaCommand(title: restore ? "Restore review type" : "Retire review type",
                               method: restore ? "media_type_restore" : "media_type_retire", subject: typeID,
                               fields: ["type_id": .string(typeID), "expected_revision": .integer(expected)])
    }

    private func loadType() async {
        do {
            let result = try await api.exact(.type(typeID))
            try Task.checkCancellation()
            type = result
        } catch is CancellationError {} catch {
            if !Task.isCancelled { issue = ownerIssue(error) }
        }
    }

    private func loadRounds(offset: Int64? = nil) async {
        guard offset == nil || !loading else { return }
        let selectedState = state
        let currentRevision = revision
        if offset == nil { rows = []; nextOffset = nil }
        loading = true
        defer { if !Task.isCancelled, currentRevision == revision, state == selectedState { loading = false } }
        do {
            let result = try await api.query("media_round_page", [
                "type_id": .string(typeID), "state": .string(selectedState.rawValue), "offset": .integer(offset ?? 0)
            ])
            try Task.checkCancellation()
            guard state == selectedState, currentRevision == revision else { return }
            try installPage(result, offset: offset)
            issue = nil
        } catch is CancellationError {} catch {
            if !Task.isCancelled, currentRevision == revision, state == selectedState { issue = ownerIssue(error) }
        }
    }

    private func installPage(_ page: WatchValue, offset: Int64?) throws {
        let received = try page.requireArray("rows").map { try MediaRow($0) }
        guard page["offset"].integer == (offset ?? 0), let hasMore = page["has_more"].bool,
              !hasMore || !received.isEmpty, received.allSatisfy({
                  $0.record["project_id"].string.opaqueID == api.project.opaqueID &&
                  $0.record["type_id"].string.opaqueID == typeID.opaqueID
              }) else { throw ClientError.invalidResponse }
        let all = offset == nil ? received : rows + received
        guard Set(all.map { $0.id.opaqueID }).count == all.count else { throw WatchIssue.changed }
        rows = all
        nextOffset = hasMore ? (offset ?? 0) + Int64(received.count) : nil
    }
}

enum MediaTypeSheet: String, Identifiable {
    case round, edit, adopt
    var id: String { rawValue }
}
