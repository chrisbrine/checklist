import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct MediaItemList: View {
    let model: MediaItemsModel
    @Binding var options: MediaListOptions
    @Binding var selected: MediaRow?
    let fields: [WatchValue]
    let loadMore: () async -> Void
    @State private var showOptions = false
    @State private var mode = MediaListMode.list

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            filters
            if let issue = model.issue { MediaError(message: issue) }
            if mode == .list { list } else { cardList }
            if model.loading { ProgressView().controlSize(.small) }
            if model.next != nil {
                Button("Load more items", action: more).disabled(model.loading)
            }
        }
        .padding(.trailing, Spacing.small)
        .onChange(of: mode) { _, mode in configure(mode) }
        .popover(isPresented: $showOptions) {
            MediaListSettings(options: $options, fields: fields).padding(Spacing.group).frame(width: 330)
        }
    }

    private var filters: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            HStack {
                dispositionPicker
                Button("List settings", systemImage: "slider.horizontal.3") { showOptions.toggle() }
                    .labelStyle(.iconOnly).help("List settings")
            }
            Picker("Review layout", selection: $mode) {
                ForEach(MediaListMode.allCases) { Text($0.rawValue).tag($0) }
            }.labelsHidden().pickerStyle(.segmented)
        }
    }

    private func more() { Task { await loadMore() } }

    private var dispositionPicker: some View {
        Picker("Disposition", selection: $options.disposition) {
            Text("All items").tag("")
            ForEach(MediaDisposition.allCases) { Text(mediaTitle($0.id)).tag($0.id) }
        }.labelsHidden()
    }

    private var list: some View {
        List(selection: Binding(get: { selected?.id }, set: select)) {
            MediaGroupedItemRows(rows: model.rows, options: options) { row in
                AnyView(itemText(row).tag(row.id))
            }
        }
        .listStyle(.plain)
        .accessibilityLabel("Media items")
    }

    private var cardList: some View {
        ScrollView {
            LazyVGrid(columns: [GridItem(.adaptive(minimum: mode == .directions ? 95 : 145))]) {
                ForEach(model.rows) { row in
                    card(row)
                }
            }
        }
    }

    private func card(_ row: MediaRow) -> some View {
        Button { select(row.id) } label: {
            itemText(row).frame(maxWidth: .infinity, alignment: .leading).checklistCard(padding: Spacing.row)
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(selected?.id == row.id ? .isSelected : [])
    }

    private func configure(_ mode: MediaListMode) {
        guard mode == .directions, fields.contains(where: { $0["id"].string == "direction" }) else { return }
        if !options.columns.contains("direction") { options.toggleColumn("direction", shown: true) }
    }

    private func select(_ id: String?) {
        selected = model.rows.first { $0.id.opaqueID == id.opaqueID }
    }

    private func itemText(_ row: MediaRow) -> some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            if mode == .directions, let direction = row.record["metadata"]["direction"].display {
                Text(direction).checklistFont(.captionStrong)
            }
            Text(row.title).checklistFont(.bodyStrong).lineLimit(2)
            Text(mediaTitle(row.record.text("disposition") ?? "pending"))
                .checklistFont(.caption).foregroundStyle(.secondary)
            let group = row.record["group_path"].array.compactMap { $0["value"].display }
            if !group.isEmpty { Text(group.joined(separator: " › ")).checklistFont(.micro) }
            ForEach(options.columns, id: \.self) { id in
                if let value = row.record["metadata"][id].display {
                    Text(value).checklistFont(.micro).foregroundStyle(.secondary).lineLimit(1)
                }
            }
        }
    }
}

enum MediaListMode: String, CaseIterable, Identifiable {
    case list = "List", cards = "Cards", directions = "Directions"
    var id: String { rawValue }
}

struct MediaListSettings: View {
    @Binding var options: MediaListOptions
    let fields: [WatchValue]

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            Picker("Sort", selection: $options.sort) {
                Text("Default").tag("")
                ForEach(MediaSort.allCases) { Text($0.rawValue).tag($0.rawValue) }
                ForEach(optionsFields) { Text($0.title).tag($0.id) }
            }
            grouping("Group by", selection: $options.group)
            grouping("Then by", selection: $options.subgroup)
            Picker("Agent suggestions", selection: Binding(get: { options.suggestionFilter }, set: { options.suggestions = $0 })) {
                ForEach(MediaSuggestionFilter.allCases) { Text($0.rawValue).tag($0) }
            }
            Toggle("Items with notes only", isOn: $options.hasNote)
            if !optionsFields.isEmpty {
                Divider()
                Text("Columns").checklistFont(.bodyStrong)
                ForEach(optionsFields) { field in
                    Toggle(field.title, isOn: column(field.id))
                }
            }
        }
    }

    private var optionsFields: [MediaRow] {
        fields.compactMap { record in
            guard let id = record["id"].string else { return nil }
            return try? MediaRow(.object(["id": .string(id), "title": .string(record.text("label") ?? id)]))
        }
    }

    private func grouping(_ title: String, selection: Binding<String>) -> some View {
        Picker(title, selection: selection) {
            Text("None").tag("")
            ForEach(optionsFields) { Text($0.title).tag($0.id) }
        }
    }

    private func column(_ id: String) -> Binding<Bool> {
        Binding(get: { options.columns.contains(id) }, set: { options.toggleColumn(id, shown: $0) })
    }
}
