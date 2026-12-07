import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

public struct DetailHistoryPage: Sendable {
    let value: WatchValue
    let raw: Data?

    public init(value: WatchValue, raw: Data?) {
        self.value = value
        self.raw = raw
    }
}

public struct DetailHistory: View {
    private let page: DetailHistoryPage
    private let subject: NoteSubject
    private let client: ChecklistClient?
    private let connected: Bool
    private let didChange: () -> Void
    @State private var tab = HistoryTab.all
    @State private var family = ""
    @State private var correction: DetailHistoryRecord?
    @State private var sources = DetailNoteSources(nil)

    private enum HistoryTab: String, CaseIterable { case all = "All", events = "Events", notes = "Notes" }

    public init(page: DetailHistoryPage, subject: NoteSubject, client: ChecklistClient?, connected: Bool,
                didChange: @escaping () -> Void) {
        self.page = page
        self.subject = subject
        self.client = client
        self.connected = connected
        self.didChange = didChange
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: Spacing.section) {
            selector
            history
        }
        .sheet(item: $correction) { note in
            if let client, connected {
                DetailCorrectionView(note: note, client: client, didChange: didChange)
            }
        }
        .onChange(of: connected) { _, live in if !live { correction = nil } }
        .task(id: connected ? page.raw : nil) { await readSources() }
    }

    private var selector: some View {
        HStack {
            Picker("History", selection: $tab) {
                ForEach(HistoryTab.allCases, id: \.self) { Text($0.rawValue).tag($0) }
            }
            .pickerStyle(.segmented)
            if tab != .notes { familyPicker }
        }
    }

    private var familyPicker: some View {
        Picker("Family", selection: $family) {
            Text("All events").tag("")
            ForEach(families, id: \.self) { Text(label($0)).tag($0) }
        }
        .onChange(of: families) { _, values in if !values.contains(family) { family = "" } }
    }

    private var events: [WatchValue] { page.value["events"].array }
    private var families: [String] { Set(events.map(Self.family)).sorted() }
    private var filteredEvents: [WatchValue] { family.isEmpty ? events : events.filter { Self.family($0) == family } }

    @ViewBuilder private var history: some View {
        let notes = DetailHistoryRecord.scoped(page.value["messages"].array, to: subject)
        switch tab {
        case .all:
            let byID = Dictionary(uniqueKeysWithValues: notes.map { ($0.id, $0) })
            let included = Self.notePlacements(filteredEvents)
            if filteredEvents.isEmpty && notes.isEmpty { emptyLabel }
            ForEach(Array(filteredEvents.enumerated()), id: \.offset) { index, event in
                DetailHistoryEvent(value: event)
                if let id = Self.message(event), included[id] == index, let note = byID[id] { noteCard(note) }
            }
            ForEach(notes.filter { included[$0.id] == nil && family.isEmpty }) { noteCard($0) }
        case .events:
            if filteredEvents.isEmpty { emptyLabel }
            ForEach(Array(filteredEvents.enumerated()), id: \.offset) { _, event in DetailHistoryEvent(value: event) }
        case .notes:
            if notes.isEmpty { emptyLabel }
            ForEach(notes) { noteCard($0) }
        }
    }

    private var emptyLabel: some View { Text("No matching history on this page").foregroundStyle(.secondary) }

    private func noteCard(_ note: DetailHistoryRecord) -> some View {
        DetailNoteCard(note: note, client: client, connected: connected, sources: sources) { correction = note }
    }

    private func readSources() async {
        let raw = connected ? page.raw : nil
        sources = DetailNoteSources(nil)
        guard let raw else { return }
        let prepare = Task.detached { DetailNoteSources(raw) }
        let slices = await withTaskCancellationHandler {
            await prepare.value
        } onCancel: { prepare.cancel() }
        if !Task.isCancelled { sources = slices }
    }

    private static func message(_ event: WatchValue) -> OpaqueID? {
        (event["data"]["message_id"].string ?? event["payload"]["message_id"].string).opaqueID
    }

    static func notePlacements(_ events: [WatchValue]) -> [OpaqueID: Int] {
        let positions = events.enumerated().compactMap { index, event in Self.message(event).map { ($0, index) } }
        return Dictionary(positions, uniquingKeysWith: { first, _ in first })
    }

    private static func family(_ event: WatchValue) -> String {
        let kind = event.text("kind", "type") ?? "history"
        return event.text("entity_kind", "entity_type") ?? String(kind.split(separator: "_").first ?? "history")
    }
}

private struct DetailHistoryEvent: View {
    let value: WatchValue

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            Text(label(value.text("kind", "type") ?? "history_entry")).checklistFont(.bodyStrong)
            facts(value, fields: ["at", "occurred_at", "created_at", "actor_display", "actor", "origin", "revision"])
            facts(value["data"], fields: ["reason", "status", "state", "verdict", "manifest_id", "correction_of", "retraction_of"])
        }
    }
}
