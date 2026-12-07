import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

package struct TicketViewMenu: View {
    private let model: WatchModel
    @State private var presets = TicketViewPresets()
    @State private var key: String?
    @State private var loadedContext: ProjectionContext?
    @State private var entry = ""
    @State private var naming = false
    @State private var issue: String?
    @State private var removal: TicketViewPreset?

    package init(model: WatchModel) { self.model = model }

    package var body: some View {
        Menu("Views", systemImage: "list.bullet.indent") {
            savedViews
            Divider()
            grouping
            ordering
            Divider()
            Button("Use project defaults", action: resetToProjectDefaults)
        }
        .task(id: context) { await load() }
        .alert("Save ticket view", isPresented: $naming) { nameInputs }
        .alert("Ticket views unavailable", isPresented: Binding(get: { issue != nil }, set: {
            if !$0 { issue = nil }
        })) { Button("OK") {} } message: {
            Text(issue ?? "")
        }
        .confirmationDialog("Remove saved view?", isPresented: removalPresented, presenting: removal) { view in
            Button("Remove \(view.name)", role: .destructive) { remove(view) }
            Button("Cancel", role: .cancel) {}
        }
    }

    private var context: ProjectionContext {
        .init(project: model.query.project.opaqueID, client: model.client.map(ObjectIdentifier.init))
    }

    @ViewBuilder private var savedViews: some View {
        ForEach(loadedContext == context ? presets.views : []) { view in
            Button(view.name) { apply(view) }
        }
        Button("Save current view…") { entry = ""; naming = true }
            .disabled(key == nil || loadedContext != context || !presets.canAdd)
        if loadedContext == context, let active = presets.activeView {
            Button("Update \(active.name)") { update(active) }
            Button("Remove \(active.name)", role: .destructive) { removal = active }
        }
    }

    private var removalPresented: Binding<Bool> {
        Binding(get: { removal != nil }, set: { if !$0 { removal = nil } })
    }

    @ViewBuilder private var nameInputs: some View {
        TextField("View name", text: $entry)
        Button("Save") { add() }.disabled(entry.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || entry.count > 80)
        Button("Cancel", role: .cancel) {}
    }

    private var grouping: some View {
        Picker("Group by", selection: control(\.grouping)) {
            Text("Status").tag(WatchTicketGrouping.status)
            Text("Epic").tag(WatchTicketGrouping.epic)
            Text("Flat").tag(WatchTicketGrouping.none)
        }
    }

    private var ordering: some View {
        Picker("Sort by", selection: control(\.order)) {
            Text("Manual order").tag(WatchTicketOrder.manual)
            Text("Priority").tag(WatchTicketOrder.priority)
            Text("Recently updated").tag(WatchTicketOrder.updated)
        }
    }

    private func control<Value>(_ property: WritableKeyPath<WatchQuery, Value>) -> Binding<Value> {
        Binding(get: { model.query[keyPath: property] }, set: { value in
            var next = model.query
            next[keyPath: property] = value
            model.setQuery(next)
        })
    }

    private func load() async {
        key = nil
        loadedContext = nil
        presets = .init()
        guard let client = model.client else { return }
        let current = context
        let original = model.query
        do {
            let preference = try await TicketViewPresets.preferenceKey(scope: client.currentScope(), project: original.project)
            guard current == context, !Task.isCancelled else { return }
            presets = .load(preference)
            key = preference
            loadedContext = current
            guard model.query == original else { return }
            if let view = presets.activeView { apply(view); return }
            guard original == WatchQuery(project: original.project) else { return }
            model.setQuery(applyingDefaults(model.project?.value, to: original))
        } catch is CancellationError {
        } catch {
            guard current == context, !Task.isCancelled else { return }
            issue = WatchIssue(error).title
        }
    }

    private func readDefaults(_ client: ChecklistClient, original: WatchQuery) async throws {
        let data = try await readProject(original.project, using: client)
        guard model.client === client, model.query == original, !Task.isCancelled else { return }
        model.setQuery(applyingDefaults(data, to: original))
    }

    private func readProject(_ project: String?, using client: ChecklistClient) async throws -> WatchValue? {
        guard let project else { return nil }
        let rows = try await fetchProjects(client, denied: [])
        guard let row = rows.first(where: { $0.id.project.opaqueID == project.opaqueID }) else { throw ClientError.revoked }
        return row.value
    }

    private func applyingDefaults(_ project: WatchValue?, to original: WatchQuery) -> WatchQuery {
        var next = original.resetTicketFilters
        next.applyDisplayDefaults(project)
        return next
    }

    private func resetToProjectDefaults() {
        guard let client = model.client else { return }
        persist { $0.active = nil }
        let original = model.query
        Task {
            do { try await readDefaults(client, original: original) }
            catch { if model.client === client, model.query == original { issue = WatchIssue(error).title } }
        }
    }

    private func apply(_ view: TicketViewPreset) {
        guard let next = model.query.restoring(view.query) else { return }
        persist { $0.active = view.id }
        model.setQuery(next)
    }

    private func add() {
        persist { $0.add(entry, query: model.query) }
    }

    private func update(_ view: TicketViewPreset) {
        persist { $0.update(model.query, id: view.id) }
    }

    private func remove(_ view: TicketViewPreset) {
        persist { $0.remove(view.id) }
    }

    private func persist(_ change: (inout TicketViewPresets) -> Void) {
        guard let key, loadedContext == context else { return }
        var latest = TicketViewPresets.load(key)
        change(&latest)
        latest.save(key)
        presets = latest
    }
}

private struct ProjectionContext: Equatable {
    let project: OpaqueID?
    let client: ObjectIdentifier?
}
