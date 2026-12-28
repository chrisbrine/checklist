import Foundation

enum AccountOrganizations: Equatable {
    case idle, loading, loaded([IntegrationOrganization]), unavailable
}

@MainActor
extension AddAccountViewModel {
    func connected(_ response: ConnectAccountResponse) async {
        let account = response.connection
        guard account.providerID == selectedProvider?.id, !account.id.isEmpty,
              editingConnection == nil || editingConnection?.state == .revoked || editingConnection?.id == account.id else {
            outcome = .failed("Checklist couldn’t verify this account. Check your connected accounts.")
            return
        }
        outcome = .connected(connection: account, scopeCount: response.readableScopeCount)
        if organizations == .unavailable && canReadOrganizations { return }
        organizations = .idle
        announce("Connected as \(account.accountDisplay).")
        await loadAccountOrganizations()
    }

    var canReadOrganizations: Bool {
        guard case .connected(let account, _) = outcome else { return false }
        return selectedProvider?.supportsDiscovery == true && account.state == .active
    }

    func loadAccountOrganizations() async {
        guard case .connected(let account, _) = outcome, canReadOrganizations, organizations != .loading else { return }
        let request = generation
        organizations = .loading
        do {
            let rows = try await readOrganizations(account, request: request)
            guard isCurrent(request) else { return }
            organizations = .loaded(rows)
        } catch {
            guard isCurrent(request) else { return }
            organizations = .unavailable
        }
    }

    private func readOrganizations(_ account: IntegrationConnection, request: Int) async throws -> [IntegrationOrganization] {
        var rows: [IntegrationOrganization] = []
        var ids = Set<String>(), cursors = Set<String>()
        var query = ScopesListRequest(connectionID: account.id)
        repeat {
            let page = try await client.fetchOrganizations(query)
            guard isCurrent(request) else { throw CancellationError() }
            guard page.connectionID == account.id, page.providerID == account.providerID else {
                throw IntegrationsClientError.invalidResponse
            }
            rows += page.organizations.filter { !$0.id.isEmpty && ids.insert($0.id).inserted }
            if !page.hasMore { return rows }
            guard let next = page.nextCursor, !next.isEmpty, cursors.insert(next).inserted else {
                throw IntegrationsClientError.invalidResponse
            }
            query.cursor = next
        } while cursors.count < 100
        throw IntegrationsClientError.invalidResponse
    }
}
