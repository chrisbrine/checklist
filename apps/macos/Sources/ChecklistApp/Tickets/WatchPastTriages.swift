import ChecklistTransport
import SwiftUI

struct WatchPastTriages: View {
    let model: WatchModel
    let focus: FocusState<WatchFocus?>.Binding
    @State private var chosen: WatchID?
    @State private var results: WatchLoad<[WatchRow]> = .loading
    @State private var loadedScope: WatchPastTriageScope?
    @State private var retry = 0

    var body: some View {
        if let projects = model.projects.value, !projects.isEmpty {
            if model.selectedProject == nil { projectPicker(projects) }
            if let scope {
                resultRows(scope)
            } else if model.status != .current {
                Label("Past Triages unavailable", systemImage: "wifi.slash")
            }
        }
    }

    private func projectPicker(_ projects: [WatchRow]) -> some View {
        Picker("Project", selection: $chosen) {
            Text("Choose a project").tag(nil as WatchID?)
            ForEach(projects) { Text($0.title).tag(Optional($0.id)) }
        }
    }

    private var scope: WatchPastTriageScope? {
        guard model.status == .current, let id = model.selectedProject ?? chosen,
              let project = model.projects.value?.first(where: { $0.id == id }) else { return nil }
        return WatchPastTriageScope(id: id, generation: project.value["grant_generation"].display,
                                    invalidation: model.invalidationID, retry: retry)
    }

    private func resultRows(_ scope: WatchPastTriageScope) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            switch loadedScope?.id == scope.id && loadedScope?.generation == scope.generation ? results : .loading {
            case .loading: ProgressView("Loading Past Triages…")
            case .failed(let issue):
                Label(issue.title, systemImage: "exclamationmark.circle")
                Button("Retry") { retry += 1 }
            case .loaded(let rows):
                pastLinks(rows)
            }
        }
        .checklistFont(.callout)
        .task(id: scope) { await read(scope) }
    }

    @ViewBuilder
    private func pastLinks(_ rows: [WatchRow]) -> some View {
        let inline = Set(model.tickets.value?.triages.map(\.id) ?? [])
        let additional = rows.filter { !inline.contains($0.id) }
        if additional.isEmpty { Text("No other past or empty Triages") }
        ForEach(additional) { triageLink($0) }
    }

    private func triageLink(_ row: WatchRow) -> some View {
        let target = WatchDestination.triage(row.id)
        return Button { model.open(target) } label: {
            Label(row.title, systemImage: ChecklistSymbol.triage)
        }
        .buttonStyle(.link)
        .id(target)
        .focused(focus, equals: .row(target))
    }

    private func read(_ scope: WatchPastTriageScope) async {
        guard let client = model.client else { return }
        let result: WatchLoad<[WatchRow]>
        do { result = .loaded(try await scope.read(client)) }
        catch { result = .failed(WatchIssue(error)) }
        guard !Task.isCancelled, self.scope == scope else { return }
        loadedScope = scope
        results = result
    }
}

private struct WatchPastTriageScope: Equatable {
    let id: WatchID
    let generation: String?
    let invalidation: UUID
    let retry: Int

    func read(_ client: ChecklistClient) async throws -> [WatchRow] {
        let project = id.project
        let fields = #"["id","name","archived","member_count"]"#
        let value = try await client.watchRead(["v1", "projects", project, "triages"],
                                              project: project, generation: generation,
                                              [.init(name: "fields", value: fields)])
        guard case .array = value["groups"] else { throw ChecklistTransport.ClientError.invalidResponse }
        return value["groups"].array.compactMap { WatchRow($0, project: project) }.filter {
            $0.value["archived"].bool == true || $0.value["member_count"].integer == 0
        }
    }
}
