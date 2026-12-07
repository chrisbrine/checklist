import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct ProjectTaxonomyPanel: View {
    let access: ProjectPanelAccess
    @State private var snapshot: ProjectTaxonomySnapshot?
    @State private var issue: String?
    @State private var editor: TaxonomySelection?
    @State private var retiring: ProjectTaxonomyRow?
    @State private var tagToRetire: ProjectTaxonomyRow?

    var body: some View {
        content
        .task(id: access.client.map(ObjectIdentifier.init)) { await load() }
        .sheet(item: $editor) { selection in
            ProjectTaxonomyForm(selection: selection, access: access)
        }
        .sheet(item: $retiring) { status in
            StatusRetirementSheet(status: status, replacements: replacements(for: status), access: access)
        }
        .confirmationDialog("Retire this tag?", isPresented: Binding(
            get: { tagToRetire != nil }, set: { if !$0 { tagToRetire = nil } }
        )) {
            Button("Retire tag", role: .destructive, action: retireTag)
        }
    }

    @ViewBuilder
    private var content: some View {
        if let snapshot {
            ForEach(ProjectTaxonomyKind.allCases) { kind in collection(kind, snapshot: snapshot) }
        } else if let issue {
            Text(issue).foregroundStyle(.secondary)
            Button("Reload statuses and tags", action: reload)
        } else {
            ProgressView().controlSize(.small)
        }
    }

    private func reload() { Task { await load() } }

    private func replacements(for status: ProjectTaxonomyRow) -> [ProjectTaxonomyRow] {
        snapshot?.rows(.status).filter { $0.category == status.category && $0.id != status.id } ?? []
    }

    private func collection(_ kind: ProjectTaxonomyKind, snapshot: ProjectTaxonomySnapshot) -> some View {
        section(kind.collection.capitalized) {
            ForEach(snapshot.rows(kind), content: taxonomyRow)
            Button("Add " + kind.rawValue + "…") { editor = .init(kind: kind, row: nil) }
                .disabled(!access.writable)
        }
    }

    private func taxonomyRow(_ row: ProjectTaxonomyRow) -> some View {
        HStack {
            Label(row.name, systemImage: row.kind == .status ? "circle.fill" : "tag")
                .foregroundStyle(Color.named(row.record.text("color") ?? ""))
            if row.kind == .status { Text(row.category.capitalized).foregroundStyle(.secondary) }
            Spacer()
            Menu {
                Button("Edit…") { editor = .init(kind: row.kind, row: row) }
                Button("Retire…", role: .destructive) { retire(row) }
            } label: {
                Image(systemName: "ellipsis")
            }
            .menuIndicator(.hidden)
            .accessibilityLabel("Actions for " + row.name)
            .disabled(!access.writable)
        }
    }

    private func load() async {
        snapshot = nil
        guard let id = access.reference?.project, let client = access.client else {
            issue = "Connect to load statuses and tags."
            return
        }
        do {
            let channel = try await access.operation.channel(for: client)
            let data = try await channel.read("taxonomy", project: id)
            snapshot = try ProjectTaxonomySnapshot(data, project: id)
            issue = nil
        } catch {
            if !Task.isCancelled { issue = WatchIssue(error).title }
        }
    }

    private func retire(_ row: ProjectTaxonomyRow) {
        if row.kind == .status { retiring = row } else { tagToRetire = row }
    }

    private func retireTag() {
        guard access.writable, let tagToRetire, let client = access.client else { return }
        access.operation.run(client, start: { channel in
            try await ProjectStep.send(tagToRetire.command("retire", over: channel), through: channel)
        }, finished: access.complete)
    }
}

struct TaxonomySelection: Identifiable {
    let id = UUID()
    let kind: ProjectTaxonomyKind
    let row: ProjectTaxonomyRow?
}

struct ProjectTaxonomyForm: View {
    let selection: TaxonomySelection
    let access: ProjectPanelAccess
    @Environment(\.dismiss) private var dismiss
    @State private var name: String
    @State private var category: String
    @State private var color: String
    @State private var order: Int

    init(selection: TaxonomySelection, access: ProjectPanelAccess) {
        self.selection = selection
        self.access = access
        _name = State(initialValue: selection.row?.name ?? "")
        _category = State(initialValue: selection.row?.category ?? "queued")
        _color = State(initialValue: selection.row?.record.text("color") ?? "teal")
        _order = State(initialValue: Int(selection.row?.record["sort_order"].integer ?? 0))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            heading((selection.row == nil ? "Add " : "Edit ") + selection.kind.rawValue)
            TextField("Name", text: $name)
            if selection.kind == .status && selection.row == nil {
                ProjectStringPicker(title: "Category", value: $category, options: Self.categories.map { ($0.capitalized, $0) })
            }
            ProjectStringPicker(title: "Color", value: $color, options: Self.colors.map { ($0.capitalized, $0) })
            TextField("Order", value: $order, format: .number)
            HStack {
                Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction)
                Spacer()
                Button(selection.row == nil ? "Add" : "Save", action: save)
                    .buttonStyle(.borderedProminent)
                    .keyboardShortcut(.defaultAction)
                    .disabled(!access.writable || cleanName.isEmpty || order < 0)
            }
        }
        .padding(Spacing.page)
        .frame(width: 420)
    }

    private var cleanName: String { name.trimmingCharacters(in: .whitespacesAndNewlines) }
    private static let colors = ["teal", "blue", "purple", "orange", "green", "pink", "red", "gray"]
    private static let categories = ["queued", "active", "review", "blocked", "parked", "done", "canceled"]

    private func save() {
        guard access.writable, let client = access.client, let project = access.reference else { return }
        let kind = selection.kind
        let row = selection.row
        var arguments: [String: WatchValue] = ["name": .string(cleanName), "color": .string(color),
                                                "sort_order": .integer(Int64(order))]
        if kind == .status && row == nil { arguments["category"] = .string(category) }
        let fields = arguments
        access.operation.run(client, start: { channel in
            let command = try row?.command("edit", fields: fields, over: channel) ??
                ProjectCommand(method: kind.rawValue + "_create", project: project.project, subject: project.project,
                               fields: fields, basis: project)
            return try await ProjectStep.send(command, through: channel)
        }, finished: access.complete)
        dismiss()
    }
}
