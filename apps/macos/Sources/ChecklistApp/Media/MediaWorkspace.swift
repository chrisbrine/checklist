import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import Foundation

package struct ProjectMediaConfiguration: Sendable {
    let types: [MediaRow]
    package private(set) var waiting: MediaWaiting?
    package private(set) var waitingIssue: String?
    var enabledTypes: [MediaRow] { types.filter { $0.record["enabled"].bool == true } }
    package var isEnabled: Bool { !enabledTypes.isEmpty }
    package var lacksCount: Bool { isEnabled && waiting == nil }

    init(types: [MediaRow]) { self.types = types }
    /// Resolve a fresh alert against this project's waiting list before opening the shared page.
    package func destination(for link: MediaReviewLink, project: String, client: ChecklistClient) async throws
        -> (link: MediaReviewLink?, notice: String?) {
        let search = MediaTakeSearch(api: .init(client: client, project: project), configuration: self)
        let found = try await search.find(link.take)
        return (found.location.map { MediaReviewLink(take: $0.item, round: $0.round.id) }, found.notice)
    }

    package static func read(project: String, client: ChecklistClient, namespace: String,
                             countingTakes: Bool = false) async throws -> Self {
        try await OwnerReadNamespace.$current.withValue(namespace) {
            let api = MediaClient(client: client, project: project, repeatsReads: false)
            var configuration = try await Self(types: api.navigation()?.types ?? [])
            if countingTakes, configuration.isEnabled { try await configuration.countTakes(api) }
            return configuration
        }
    }

    /// The tab stays available without the count, for example on a server that has no such list.
    private mutating func countTakes(_ api: MediaClient) async throws {
        do { waiting = try await MediaWaiting.read(api) }
        catch is CancellationError { throw CancellationError() }
        catch { waitingIssue = "Checklist could not read which takes wait for you. \(ownerIssue(error))" }
    }
}

struct MediaNavigation {
    let projection: MediaProjection
    let types: [MediaRow]

    init(_ response: Projection, project: String) throws {
        let value = try response.decode(WatchValue.self)
        types = try value.requireArray("types").map { try MediaRow($0) }
        guard Set(types.map { $0.id.opaqueID }).count == types.count,
              types.allSatisfy({ $0.record["project_id"].string.opaqueID == project.opaqueID }) else {
            throw ClientError.invalidResponse
        }
        projection = .init(value: value, etag: response.etag)
    }
}

extension MediaClient {
    func navigation() async throws -> MediaNavigation? {
        do {
            return try await MediaNavigation(projection("media_navigation", reusable: true), project: project)
        } catch let error as ClientError where error.isUnavailableProjection {
            return nil
        }
    }
}
