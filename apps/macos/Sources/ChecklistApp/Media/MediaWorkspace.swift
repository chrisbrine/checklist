import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

package struct ProjectMediaConfiguration: Sendable {
    let types: [MediaRow]
    let observation = UUID()

    var enabledTypes: [MediaRow] { types.filter { $0.record["enabled"].bool == true } }
    package var isEnabled: Bool { !enabledTypes.isEmpty }

    package static func read(project: String, client: ChecklistClient, namespace: String) async throws -> Self {
        try await OwnerReadNamespace.$current.withValue(namespace) {
            let api = MediaClient(client: client, project: project)
            let navigation = try await api.navigation()
            return Self(types: navigation?.types ?? [])
        }
    }
}

package struct MediaWorkspace: View {
    let api: MediaClient
    let configuration: ProjectMediaConfiguration
    let openTicket: (WatchID) -> Void

    @State private var selectedType: String?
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
            header
            if let current = typeID {
                MediaTypeWorkspace(api: api, typeID: current, refresh: refresh, openTicket: openTicket)
                    .id(current)
            }
        }
        .padding(Spacing.section)
        .onChange(of: configuration.observation) { _, _ in refresh = UUID() }
    }

    private var typeID: String? {
        let enabled = configuration.enabledTypes
        return enabled.first(where: { $0.id.opaqueID == selectedType.opaqueID })?.id ?? enabled.first?.id
    }

    private var header: some View {
        HStack {
            Picker("Review type", selection: Binding(get: { typeID }, set: { selectedType = $0 })) {
                ForEach(configuration.enabledTypes) { row in Text(row.title).tag(Optional(row.id)) }
            }
            .fixedSize()
            Spacer()
            Button("Refresh media", systemImage: "arrow.clockwise") { refresh = UUID() }
                .labelStyle(.iconOnly).help("Refresh media")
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
