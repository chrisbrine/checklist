import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

package struct ProjectMediaConfiguration: Sendable {
    let types: [MediaRow]
    package private(set) var waiting: MediaWaiting?
    /// Why the number of waiting takes is unknown.
    private(set) var waitingIssue: String?
    let observation = UUID()

    var enabledTypes: [MediaRow] { types.filter { $0.record["enabled"].bool == true } }
    package var isEnabled: Bool { !enabledTypes.isEmpty }
    /// The types are known, but the count could not be read.
    package var lacksCount: Bool { isEnabled && waiting == nil }

    init(types: [MediaRow]) { self.types = types }

    package static func read(project: String, client: ChecklistClient, namespace: String,
                             countingTakes: Bool = false) async throws -> Self {
        try await OwnerReadNamespace.$current.withValue(namespace) {
            let api = MediaClient(client: client, project: project, repeatsReads: false)
            var configuration = try await Self(types: api.navigation()?.types ?? [])
            if countingTakes, configuration.isEnabled { try await configuration.countTakes(api) }
            return configuration
        }
    }

    /// The tab stays available without the count, for example on a server that has no such list.
    private mutating func countTakes(_ api: MediaClient) async throws {
        do { waiting = try await MediaWaiting.read(api) }
        catch is CancellationError { throw CancellationError() }
        catch { waitingIssue = "Checklist could not read which takes wait for you. \(ownerIssue(error))" }
    }
}

package struct MediaWorkspace: View {
    let api: MediaClient
    let configuration: ProjectMediaConfiguration
    let openTicket: (WatchID) -> Void

    @Environment(\.mediaReviewLink) private var link
    @State private var selectedType: String?
    @State private var location: MediaTakeLocation?
    @State private var notice: String?
    @State private var locating = true
    @State private var refresh = UUID()

    package init(
        project: String, client: ChecklistClient, configuration: ProjectMediaConfiguration,
        sendChunk: (@Sendable (MediaReservedChunk) async throws -> Void)? = nil,
        openTicket: @escaping (WatchID) -> Void
    ) {
        api = MediaClient(client: client, project: project, sendChunk: sendChunk)
        self.configuration = configuration
        self.openTicket = openTicket
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            if locating || typeID == nil { top }
            if locating {
                ProgressView("Opening Media review…").frame(maxWidth: .infinity, maxHeight: .infinity)
            } else if let current = typeID {
                MediaTypeWorkspace(api: api, typeID: current, refresh: refresh, openTicket: openTicket,
                                   entry: location.map(MediaTypeEntry.take) ?? .rounds)
                    .id([current, location?.id.uuidString])
                    .environment(\.mediaHeader, AnyView(VStack(alignment: .leading, spacing: Spacing.control) { top }))
            }
        }
        .padding(Spacing.section)
        .task(id: link) { await locate(link?.take) }
        .onChange(of: configuration.observation) { _, _ in
            refresh = UUID()
            guard let takes = configuration.waiting?.takes, let item = location?.item else { return }
            location?.waits = takes.contains { $0.id.id.opaqueID == item.opaqueID }
        }
    }

    @ViewBuilder private var top: some View {
        MediaPickers(next: next) { header }
        ForEach([configuration.waitingIssue, notice].compactMap { $0 }, id: \.self) { MediaError(message: $0) }
    }

    private var typeID: String? {
        let enabled = configuration.enabledTypes
        return enabled.first(where: { $0.id.opaqueID == selectedType.opaqueID })?.id ?? enabled.first?.id
    }

    @ViewBuilder private var waitingTakes: some View {
        if let waiting = configuration.waiting, !waiting.takes.isEmpty {
            Button(waiting.summary) { Task { await locate(nil) } }.buttonStyle(.link).help("Open the first waiting take")
        }
    }

    private func next(after round: String?) -> (() -> Void)? {
        guard let take = configuration.waiting?.next(after: round) else { return nil }
        return { Task { await locate(take) } }
    }

    private func chooseType(_ type: String?) {
        selectedType = type
        location = nil
    }

    /// Open the round of the alert's take or of the first waiting take. Without one, start on Open rounds.
    private func locate(_ take: String?) async {
        notice = nil
        do {
            let found = try await MediaTakeSearch(api: api, configuration: configuration).find(take)
            try Task.checkCancellation()
            location = found.location
            selectedType = found.location?.type ?? selectedType
            notice = found.notice
        } catch {
            if !Task.isCancelled { notice = ownerIssue(error) }
        }
        if !Task.isCancelled { locating = false }
    }

    private var header: some View {
        HStack {
            Picker("Review type", selection: Binding(get: { typeID }, set: chooseType)) {
                ForEach(configuration.enabledTypes) { row in Text(row.title).tag(Optional(row.id)) }
            }
            .fixedSize()
            Spacer()
            waitingTakes
            Button("Refresh media", systemImage: "arrow.clockwise") { refresh = UUID() }
                .labelStyle(.iconOnly).help("Refresh media")
        }
    }
}
