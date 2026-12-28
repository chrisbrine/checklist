import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct MediaTypeWorkspace: View {
    let api: MediaClient
    let typeID: String
    let refresh: UUID
    let openTicket: (WatchID) -> Void
    private let entry: MediaTypeEntry

    @Environment(\.mediaHeader) private var controls
    @State private var issue: String?
    @State private var revision = UUID()
    @State private var state: MediaRoundState
    @State private var rows: [MediaRow] = []
    @State private var roundID: String?
    @State private var transferredState: MediaRoundState?
    @State private var offset: Int64 = 0
    @State private var priorOffsets: [Int64] = []
    @State private var nextOffset: Int64?
    @State private var loading = false
    @State private var creatingRound = false
    @State private var opening: Bool

    init(api: MediaClient, typeID: String, refresh: UUID, openTicket: @escaping (WatchID) -> Void, entry: MediaTypeEntry) {
        self.api = api
        self.typeID = typeID
        self.refresh = refresh
        self.openTicket = openTicket
        self.entry = entry
        _state = State(initialValue: entry.take?.state ?? (entry == .history ? .canceled : .open))
        _roundID = State(initialValue: entry.take?.round.id)
        _opening = State(initialValue: entry == .rounds)
    }

    private var historyOnly: Bool { entry == .history }

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            if roundID == nil { above }
            roundDetail.environment(\.mediaHeader, AnyView(VStack(alignment: .leading, spacing: Spacing.control) { above }))
        }
        .task(id: "\(state.rawValue):\(refresh):\(revision):\(offset)") { await loadRounds() }
        .onChange(of: state, changeState)
        .sheet(isPresented: $creatingRound) {
            MediaCreateRound(api: api, typeID: typeID) { id in
                roundChanged(.draft)
                roundID = id
                creatingRound = false
            }
            .administration(.newRound(typeID), client: api.client, project: api.project, sheet: true) { revision = UUID() }
        }
    }

    @ViewBuilder private var above: some View {
        controls
        if let issue { MediaError(message: issue) }
        MediaPickers { roundList.disabled(loading) }
    }

    private var roundList: some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: Spacing.control) { roundPickers; pageControls }
            VStack(alignment: .leading, spacing: Spacing.small) { roundPickers; pageControls }
        }
    }

    private var roundPickers: some View {
        HStack(spacing: Spacing.control) {
            Picker("Round status", selection: $state) {
                ForEach(MediaRoundState.allCases) { Text(mediaTitle($0.rawValue)).tag($0) }
            }
            .fixedSize()
            Picker("Round", selection: $roundID) {
                Text("Choose a round").tag(String?.none)
                ForEach(roundChoices) { row in Text(row.title).tag(Optional(row.id)) }
            }
            .disabled(roundChoices.isEmpty)
        }
    }

    /// The waiting take's round can be on a later page than the one shown.
    private var roundChoices: [MediaRow] {
        guard let round = entry.take?.round, roundID == round.id, !rows.contains(where: { $0.id == round.id }) else { return rows }
        return [round] + rows
    }

    private var pageControls: some View {
        HStack(spacing: Spacing.small) {
            if loading { ProgressView().controlSize(.small) }
            if !priorOffsets.isEmpty { Button("Previous rounds", action: previousPage).disabled(loading) }
            if let nextOffset { Button("More rounds") { nextPage(nextOffset) }.disabled(loading) }
            if !historyOnly { Button("New round…") { creatingRound = true } }
        }
    }

    @ViewBuilder private var roundDetail: some View {
        if let roundID {
            MediaRoundWorkspace(api: api, roundID: roundID, openTicket: openTicket,
                                changed: roundChanged, access: .init(refresh: refresh, historyOnly: historyOnly),
                                take: entry.take.flatMap { $0.waits && $0.round.id == roundID ? $0.item : nil })
                .id(roundID)
        } else {
            ContentUnavailableView(loading || !rows.isEmpty ? "Choose a round" : "No \(state.rawValue) rounds",
                                   systemImage: "rectangle.stack")
        }
    }

    private func changeState(_ old: MediaRoundState, _ new: MediaRoundState) {
        if transferredState != new { roundID = nil }
        transferredState = nil
        offset = 0
        priorOffsets = []
    }

    private func previousPage() {
        guard let previous = priorOffsets.popLast() else { return }
        roundID = nil
        offset = previous
    }

    private func nextPage(_ next: Int64) {
        roundID = nil
        priorOffsets.append(offset)
        offset = next
    }

    private func roundChanged(_ new: MediaRoundState?) {
        if let new, new != state {
            transferredState = new
            state = new
        }
        revision = UUID()
    }

    /// Start on the rounds that wait for the owner: Open first, Draft when nothing is open.
    private func settle() {
        let landing = MediaRoundLanding(opening: opening, state: state, rows: rows, more: nextOffset != nil)
        opening = false
        if let next = landing.state { state = next }
        else if roundID == nil { roundID = landing.round }
    }

    private func loadRounds() async {
        let offset = offset
        let selectedState = state
        let currentRevision = revision
        loading = true
        defer {
            if !Task.isCancelled, currentRevision == revision, state == selectedState, offset == self.offset { loading = false }
        }
        do {
            let result = try await MediaRoundPage.read(api: api, type: typeID, state: selectedState, offset: offset)
            try Task.checkCancellation()
            guard state == selectedState, currentRevision == revision, offset == self.offset else { return }
            rows = result.rows
            nextOffset = result.next
            issue = nil
            settle()
        } catch is CancellationError {} catch {
            if !Task.isCancelled, currentRevision == revision, state == selectedState, offset == self.offset {
                rows = []
                nextOffset = nil
                issue = ownerIssue(error)
            }
        }
    }
}

/// How a type's rounds open: on the rounds that wait for the owner, in read-only history, or on one waiting take.
enum MediaTypeEntry: Equatable {
    case rounds, history, take(MediaTakeLocation)

    var take: MediaTakeLocation? { if case .take(let location) = self { location } else { nil } }
}

struct MediaRoundLanding: Equatable {
    var state: MediaRoundState?
    var round: String?

    init(opening: Bool, state current: MediaRoundState, rows: [MediaRow], more: Bool) {
        if opening, current == .open, rows.isEmpty { state = .draft }
        else if rows.count == 1, !more { round = rows[0].id }
    }
}

struct MediaRoundPage {
    let rows: [MediaRow]
    let next: Int64?

    static func read(api: MediaClient, type: String, state: MediaRoundState, offset: Int64) async throws -> Self {
        let page = try await api.query("media_round_page", [
            "type_id": .string(type), "state": .string(state.rawValue), "offset": .integer(offset)
        ])
        try Task.checkCancellation()
        let rows = try page.requireArray("rows").map { try MediaRow($0) }
        guard page["offset"].integer == offset, let hasMore = page["has_more"].bool,
              !hasMore || !rows.isEmpty, rows.allSatisfy({
                  $0.record["project_id"].string.opaqueID == api.project.opaqueID &&
                  $0.record["type_id"].string.opaqueID == type.opaqueID &&
                  $0.record["state"].string == state.rawValue
              }) else { throw ClientError.invalidResponse }
        guard Set(rows.map { $0.id.opaqueID }).count == rows.count else { throw WatchIssue.changed }
        let next = offset.addingReportingOverflow(Int64(rows.count))
        guard !next.overflow else { throw ClientError.invalidResponse }
        return .init(rows: rows, next: hasMore ? next.partialValue : nil)
    }
}
