import ChecklistOwner
import ChecklistStyle
import ChecklistWatchCore
import SwiftUI

struct DashboardProjectPicker: View {
    let title: String
    let watcher: WatchModel
    @Binding var selected: WatchID?
    let archived: Bool

    var body: some View {
        Picker(title, selection: $selected) {
            Text("All projects").tag(nil as WatchID?)
            if let selected, !projects.contains(where: { $0.id == selected }) {
                Text("Unavailable project").tag(Optional(selected))
            }
            ForEach(projects) {
                Text($0.title).tag(Optional($0.id))
            }
        }
    }

    private var projects: [WatchRow] {
        (watcher.projects.value ?? []).filter { archived || $0.value["archived"].bool != true }
    }
}

struct DashboardReadFailure: View {
    let issue: WatchIssue
    let retry: () -> Void

    var body: some View {
        HStack(spacing: Spacing.control) {
            Text(issue.title).foregroundStyle(Color.checklistSecondaryText)
            Button("Retry", action: retry).buttonStyle(.link)
        }
        .checklistFont(.caption)
    }
}

struct DashboardPagination: View {
    let previous: (() -> Void)?
    let next: (() -> Void)?

    var body: some View {
        HStack(spacing: Spacing.control) {
            if let previous { Button("Previous page", action: previous) }
            if let next { Button("Next page", action: next) }
        }
    }
}

struct DashboardSearchField: View {
    let prompt: String
    @Binding var text: String
    @FocusState private var focused: Bool

    var body: some View {
        HStack(spacing: Spacing.tight) {
            TextField(prompt, text: $text).textFieldStyle(.roundedBorder).focused($focused)
            if !text.isEmpty {
                Button("Clear search", systemImage: "xmark.circle.fill", action: clear)
                    .labelStyle(.iconOnly).buttonStyle(.borderless)
            }
        }
        .toolbar {
            ToolbarItem {
                Button("Find", systemImage: "magnifyingglass", action: focus)
                    .keyboardShortcut("f", modifiers: .command)
            }
        }
    }

    private func focus() { focused = true }
    private func clear() { text = ""; focus() }
}
