import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

public struct MediaWorkspace: View {
    let api: MediaClient
    let openTicket: (WatchID) -> Void

    @State private var types: [MediaRow] = []
    @State private var selectedType: String?
    @State private var issue: String?
    @State private var refresh = UUID()
    @State private var creatingType = false
    @State private var loading = true

    public init(
        project: String, client: ChecklistClient,
        sendChunk: (@Sendable (MediaReservedChunk) async throws -> Void)? = nil,
        openTicket: @escaping (WatchID) -> Void
    ) {
        api = MediaClient(client: client, project: project, sendChunk: sendChunk)
        self.openTicket = openTicket
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            header
            if let issue { MediaError(message: issue) }
            HSplitView {
                typeList.frame(minWidth: 190, idealWidth: 210, maxWidth: 300)
                selectedTypeDetail
            }
        }
        .padding(Spacing.page)
        .task(id: refresh) { await loadTypes() }
        .sheet(isPresented: $creatingType) {
            MediaTypeEditor(api: api, existing: nil) { type in
                selectedType = type
                refresh = UUID()
                creatingType = false
            }
        }
    }

    @ViewBuilder private var selectedTypeDetail: some View {
        if let selectedType {
            MediaTypeWorkspace(api: api, typeID: selectedType, refresh: refresh, openTicket: openTicket, changedType: reload)
                .id(selectedType).frame(minWidth: 490)
        } else {
            empty.frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    private func reload() { refresh = UUID() }

    private var header: some View {
        HStack {
            Text("Media").checklistFont(.pageTitle).accessibilityAddTraits(.isHeader)
            Spacer()
            Button("New review type", systemImage: "plus") { creatingType = true }
            Button("Refresh media", systemImage: "arrow.clockwise") { refresh = UUID() }
                .labelStyle(.iconOnly).help("Refresh media")
        }
    }

    private var typeList: some View {
        List(selection: $selectedType) {
            Section("Review types") {
                ForEach(types) { type in
                    typeRow(type)
                }
            }
        }
        .listStyle(.sidebar)
        .accessibilityLabel("Review types")
    }

    private func typeRow(_ type: MediaRow) -> some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            Text(type.title).lineLimit(1).checklistFont(.bodyStrong)
            Text(mediaTitle(type.record.text("state") ?? "draft"))
                .foregroundStyle(.secondary).checklistFont(.caption)
        }.tag(type.id)
    }

    @ViewBuilder private var empty: some View {
        if loading { ProgressView("Loading review types…") }
        else { ContentUnavailableView("Choose a review type", systemImage: "photo.on.rectangle.angled") }
    }

    private func loadTypes() async {
        loading = true
        defer { if !Task.isCancelled { loading = false } }
        do {
            let response = try await api.query("media_navigation")
            let rows = try response.requireArray("types").map { try MediaRow($0) }
            guard Set(rows.map { $0.id.opaqueID }).count == rows.count,
                  rows.allSatisfy({ $0.record["project_id"].string.opaqueID == api.project.opaqueID }) else {
                throw ClientError.invalidResponse
            }
            try Task.checkCancellation()
            types = rows
            if !rows.contains(where: { $0.id.opaqueID == selectedType.opaqueID }) { selectedType = rows.first?.id }
            issue = nil
        } catch is CancellationError {} catch {
            if !Task.isCancelled { issue = ownerIssue(error) }
        }
    }
}

struct MediaError: View {
    let message: String

    var body: some View {
        Label(message, systemImage: "exclamationmark.circle")
            .checklistFont(.caption)
            .foregroundStyle(.secondary)
            .textSelection(.enabled)
            .frame(maxWidth: .infinity, alignment: .leading)
            .checklistCard(padding: Spacing.control)
    }
}
