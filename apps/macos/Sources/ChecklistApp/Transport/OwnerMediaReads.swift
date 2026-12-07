import Foundation

extension ChecklistClient {
    public enum MediaRead: String, Sendable {
        case publicationPreview = "media_publication_preview"
        case originalLease = "media_original_read"
    }

    public func readMedia(_ operation: MediaRead, project: String, body: Data) async throws -> Projection {
        try ensureOpen()
        guard body.count <= 16 * 1024,
              let fields = try JSONSerialization.jsonObject(with: body) as? [String: Any],
              (fields["project_id"] as? String).opaqueID == project.opaqueID else {
            throw ClientError.invalidRequest
        }
        let canonical = try CanonicalJSON.encode(body)
        guard !deniedProjects.contains(project.opaqueID) else { throw ClientError.revoked }
        guard let scope = binding?.scope else { throw ClientError.pairingRequired }
        let stamp = authorityStamp
        var request = try http.request("POST", ["v1", "commands", operation.rawValue], token: token())
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = canonical
        let key = ProjectionKey(installation: scope,
                                query: QueryIdentity(url: request.url!, projectID: project, generation: canonical.sha256))
        let id = UUID()
        guard reads[key] != nil || reads.count < 64 else { throw ClientError.stale }
        reads[key]?.task.cancel()
        let outgoing = request
        let task = Task { [http] in try await http.exchange(outgoing) }
        reads[key] = ActiveRead(id: id, task: task)
        defer { if reads[key]?.id == id { reads[key] = nil } }
        let reply = try await withTaskCancellationHandler { try await task.value } onCancel: { task.cancel() }
        try checkStamp(stamp)
        guard !deniedProjects.contains(project.opaqueID) else { throw ClientError.revoked }
        guard reads[key]?.id == id else { throw ClientError.stale }
        noteRefusal(reply.response.statusCode, project: project)
        try reply.validate()
        guard reply.noStore, reply.response.mimeType == "application/json" else { throw ClientError.invalidResponse }
        try CanonicalJSON.validate(reply.body)
        return Projection(body: reply.body, etag: nil)
    }
}
