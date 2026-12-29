import Foundation

extension ChecklistClient {
    package func reissueUpload(
        project: String, upload: String, command: String, version: Int64, digest: String
    ) async throws -> WatchValue? {
        guard upload.isWireUUID, command.isWireUUID, version > 0, digest.isDigest else { throw ClientError.invalidRequest }
        guard live else { throw ClientError.stale }
        let scope = try currentProjectScope(project)
        let stamp = authorityStamp
        var request = try http.request("POST", ["v1", "projects", project, "uploads", upload, "reissue"], token: token())
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        let fields: [String: WatchValue] = ["reservation_command_id": .string(command), "object_version": .integer(version),
                                             "sha256": .string(digest)]
        request.httpBody = try JSONEncoder().encode(fields)
        let reply = try await http.exchange(request, limit: 24 * 1024)
        try checkStamp(stamp)
        guard live, try currentProjectScope(project) == scope else { throw ClientError.stale }
        noteRefusal(reply.response.statusCode, project: project)
        do { try reply.validate() }
        catch ClientError.refused(404, nil) { return nil }
        catch ClientError.refused(404, "NOT_FOUND") where !reply.noStore { return nil }
        catch ClientError.refused(501, _) { return nil }
        guard reply.noStore, reply.response.mimeType == "application/json" else { throw ClientError.invalidResponse }
        try CanonicalJSON.validate(reply.body)
        let envelope = try JSONDecoder().decode(WatchValue.self, from: reply.body)
        guard envelope["reservation_command_id"].string.opaqueID == command.opaqueID else { throw ClientError.invalidResponse }
        return envelope["data"]
    }
}
