import ChecklistTransport
import Foundation

package struct MediaExampleAddress: Hashable, Sendable {
    package let project: String
    package let round: String
    package let target: String
    package let decision: String

    package init(project: String, round: String, target: String, decision: String) {
        (self.project, self.round, self.target, self.decision) = (project, round, target, decision)
    }

    var fields: [String: WatchValue] {
        ["round_id": .string(round), "target_id": .string(target), "decision_id": .string(decision)]
    }
}

package struct MediaExampleOriginal: Hashable, Sendable {
    package let address: MediaExampleAddress
    package let reference: String
    package let name: String
    package let version: Int64
    package let bytes: Int64
    package let digest: String

    package init(address: MediaExampleAddress, reference: String, slot: WatchValue, original: WatchValue) throws {
        guard UUID(uuidString: reference) != nil, original["object_id"].string.opaqueID == reference.opaqueID,
              original["availability"].string == "available", original["sha256"] == slot["sha256"],
              original["object_version"] == slot["object_version"], original["size"] == slot["size"],
              let bytes = original["size"].integer, bytes >= 0 else { throw WatchIssue.changed }
        self.address = address
        self.reference = reference
        self.bytes = bytes
        name = try original.requiredText("name")
        version = try original.requiredRevision("object_version")
        digest = try original.requiredText("sha256")
    }

    package func read(using client: ChecklistClient) async throws -> EvidenceFile {
        let scope = try await client.currentProjectScope(address.project)
        var fields = address.fields
        fields["reference_id"] = .string(reference)
        let lease = try await client.ownerMediaRead(.exampleLease, project: address.project, fields: fields)
        let id = try lease.requiredText("lease_id")
        guard UUID(uuidString: id) != nil else { throw ClientError.invalidResponse }
        let url: URL
        do { url = try await download(lease, client: client, scope: scope) }
        catch {
            _ = await release(id, client: client, scope: scope)
            throw error
        }
        let released = await release(id, client: client, scope: scope)
        let file = EvidenceFile.stagedOriginal(url: url, version: version, sha256: digest, released: released)
        do {
            guard try await client.currentProjectScope(address.project) == scope else { throw ClientError.stale }
            return file
        } catch { file.discard(); throw error }
    }

    private func download(_ lease: WatchValue, client: ChecklistClient, scope: InstallationScope) async throws -> URL {
        let file = lease["attachment"]
        guard lease["reference_id"].string.opaqueID == reference.opaqueID, file["id"].string.opaqueID == reference.opaqueID,
              file["object_version"].integer == version, file["size"].integer == bytes, file["sha256"].string == digest,
              file["name"].string == name, lease["expires_at"].string == lease["transfer"]["expires_at"].string
        else { throw WatchIssue.changed }
        let grant = try EvidenceReader.transferGrant(lease["transfer"], project: address.project, scope: scope,
                                                     bytes: bytes, digest: digest)
        return try await EvidenceReader(client: client).verifiedFile(grant, name: name, type: nil)
    }

    private func release(_ id: String, client: ChecklistClient, scope: InstallationScope) async -> Bool {
        await Task.detached {
            guard (try? await client.currentProjectScope(address.project)) == scope,
                  let response = try? await client.ownerMediaRead(.exampleRelease, project: address.project,
                                                                  fields: ["lease_id": .string(id)]) else { return false }
            return response["lease_id"].string.opaqueID == id.opaqueID && response["closed"].bool == true &&
                response["state"].string == "released"
        }.value
    }
}
