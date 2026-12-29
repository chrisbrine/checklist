import ChecklistIntegrationModels
import ChecklistTransport
import Foundation

extension WatchQuery {
    func sourceWireFields(includeSources: Bool) -> [String: WatchValue] {
        let selection = TicketSourceFilterSelection(
            sourceProvider: sourceProvider,
            externalState: externalState.flatMap(ExternalStateFilter.init(rawValue:))
        )
        return ExternalSourceFilterLogic.wireViewFields(
            selection: selection, serverReturnedSourcesFacet: includeSources
        ).mapValues(WatchValue.string)
    }
}

extension WatchModel {
    func scheduleIntegrationProvidersLoad(client: ChecklistClient) {
        providerRead?.cancel()
        providerRead = Task { [weak self] in
            await self?.loadIntegrationProviders(using: client)
        }
    }

    private func loadIntegrationProviders(using client: ChecklistClient) async {
        do {
            let projection = try await client.read(.init(["v1", "queries", "integration_providers"], reusable: false))
            guard !Task.isCancelled, self.client === client else { return }
            let envelope = try IntegrationsJSONCodec.makeDecoder().decode(WatchProvidersEnvelope.self, from: projection.body)
            integrationProviders = Dictionary(uniqueKeysWithValues: envelope.data.providers.map { ($0.id, $0) })
            integrationsAvailable = true
        } catch let error as ClientError where error.isUnavailableProjection {
            guard !Task.isCancelled, self.client === client else { return }
            integrationProviders = [:]
            integrationsAvailable = false
        } catch {
            // Keep prior availability state on transient offline or cancellation errors.
        }
    }
}

private struct WatchProvidersEnvelope: Decodable {
    struct Payload: Decodable { let providers: [IntegrationProviderManifest] }
    let data: Payload
}

package func fetchProjects(_ client: ChecklistClient, denied: Set<OpaqueID>) async throws -> [WatchRow] {
    let result = try await client.watchRead(["v1", "projects"], [.init(name: "include_archived", value: "true")])
    guard case .array = result["projects"] else { throw ClientError.invalidResponse }
    return result["projects"].array.compactMap {
        WatchRow($0, project: $0["id"].string)
    }.filter { !denied.contains($0.id.project.opaqueID) }
}

package struct TicketFetchScope: Sendable {
    package let generation: String?
    package let denied: Set<OpaqueID>
    package let includeSources: Bool

    package init(generation: String?, denied: Set<OpaqueID>, includeSources: Bool = false) {
        self.generation = generation
        self.denied = denied
        self.includeSources = includeSources
    }
}

package func fetchTickets(_ client: ChecklistClient, query: WatchQuery, cursor: String?,
                          scope: TicketFetchScope) async throws -> (page: WatchTicketPage, reset: Bool) {
    func read(_ cursor: String?) async throws -> WatchTicketPage {
        let response = try await client.readWatchProjection(
            query.request(cursor: cursor, generation: scope.generation, includeSources: scope.includeSources)
        )
        return try WatchTicketPage(response.decode(WatchValue.self), project: query.project, excluding: scope.denied)
    }
    do { return (try await read(cursor), false) }
    catch ClientError.refused(_, "CURSOR_RESET") where cursor != nil { return (try await read(nil), true) }
}

extension ChecklistClient {
    package func watchRead(_ path: [String], project: String? = nil, generation: String? = nil,
                           _ arguments: [URLQueryItem] = []) async throws -> WatchValue {
        try await readWatchProjection(.init(path, arguments: arguments, projectID: project, scopeGeneration: generation))
            .decode(WatchValue.self)
    }
}
