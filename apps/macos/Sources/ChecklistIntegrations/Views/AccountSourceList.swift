import ChecklistStyle
import SwiftUI

/// Read-only, unfiltered account inventory. Only project settings can create a link.
struct AccountSourceList: View {
    let model: AddAccountViewModel
    let account: IntegrationConnection
    let generation: Int
    @State private var rows: [String] = []
    @State private var cursors = Set<String>()
    @State private var next: String?
    @State private var loading = false
    @State private var failed = false
    @State private var refresh = 0

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Text(account.providerID == "github" ? "Accessible repositories" : "Accessible Sentry projects")
                .checklistFont(.bodyStrong)
            if !rows.isEmpty { sourceRows }
            if loading {
                ProgressView("Checking access…").controlSize(.small)
            } else if failed {
                Text("Couldn’t load sources. Your account is still connected.")
                Button("Retry sources") { refresh += 1 }
            } else if next != nil {
                Button("Load more") { refresh += 1 }
            } else if rows.isEmpty {
                Text("No accessible sources found.")
            }
        }
        .task(id: refresh) { await load() }
    }

    private var sourceRows: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: Spacing.small) {
                ForEach(rows, id: \.self) { Text(verbatim: $0) }
            }
        }.frame(maxHeight: 120)
    }

    private func load() async {
        guard model.isCurrent(generation), case .loaded = model.organizations else { return }
        loading = true
        defer { loading = false }
        do {
            let request = ScopesListRequest(connectionID: account.id, cursor: next, limit: 50)
            let page = try await model.client.fetchScopes(request)
            guard model.isCurrent(generation), case .loaded = model.organizations else { return }
            try append(page)
            failed = false
        } catch {
            if model.isCurrent(generation) { failed = true }
        }
    }

    private func append(_ page: IntegrationScopesPage) throws {
        guard page.connectionID == account.id, page.providerID == account.providerID else {
            throw IntegrationsClientError.invalidResponse
        }
        if page.hasMore {
            guard let cursor = page.nextCursor, !cursor.isEmpty, cursors.insert(cursor).inserted else {
                throw IntegrationsClientError.invalidResponse
            }
        }
        var seen = Set(rows)
        rows += page.scopes.map(\.canonicalID).filter { !$0.isEmpty && seen.insert($0).inserted }
        next = page.hasMore ? page.nextCursor : nil
    }
}
