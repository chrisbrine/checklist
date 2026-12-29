import Foundation

extension ChecklistClient {
    public enum MediaRead: String, Sendable {
        case publicationPreview = "media_publication_preview"
        case originalLease = "media_original_read"
        case exampleLease = "media_example_read_lease"
        case exampleRelease = "media_example_read_release"
    }

    public func readMedia(_ operation: MediaRead, project: String, body: Data) async throws -> Projection {
        try await readCommandProjection(operation.rawValue, project: project, body: body)
    }

    package func readReviewPreparation(project: String, body: Data) async throws -> Projection {
        try await readCommandProjection("review_prepare", project: project, body: body, replyLimit: 256 * 1024)
    }

    private func readCommandProjection(
        _ method: String, project: String, body: Data, replyLimit: Int? = nil
    ) async throws -> Projection {
        try ensureOpen()
        guard body.count <= 16 * 1024,
              let fields = try JSONSerialization.jsonObject(with: body) as? [String: Any],
              (fields["project_id"] as? String).opaqueID == project.opaqueID else {
            throw ClientError.invalidRequest
        }
        let canonical = try CanonicalJSON.encode(body)
        guard !deniedProjects.contains(project.opaqueID) else { throw ClientError.revoked }
        guard let scope = binding?.scope else { throw ClientError.pairingRequired }
        var request = try http.request("POST", ["v1", "commands", method], token: token())
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = canonical
        let tag = OwnerReadNamespace.current ?? (method == MediaRead.publicationPreview.rawValue || method == "review_prepare" ? nil : UUID().uuidString)
        let generation = tag.map { $0 + "\n" + canonical.sha256 } ?? canonical.sha256
        let key = ProjectionKey(installation: scope, query: QueryIdentity(url: request.url!, projectID: project, generation: generation))
        return try await exchangeProjection(request, key: key, limit: replyLimit, denied: .revoked) { reply in
            try reply.validate()
            guard reply.noStore, reply.response.mimeType == "application/json" else { throw ClientError.invalidResponse }
            try CanonicalJSON.validate(reply.body)
            return Projection(body: reply.body, etag: nil)
        }
    }
}
