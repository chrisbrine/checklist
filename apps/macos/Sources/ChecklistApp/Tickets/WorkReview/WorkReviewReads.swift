import ChecklistOwner
import ChecklistTransport
import ChecklistWatchCore
import Foundation

struct WorkReviewRead: Sendable {
    let client: ChecklistClient
    let ticket: WatchID

    var project: [String] { ["v1", "projects", ticket.project] }
    var ticketPath: [String] { project + ["tickets", ticket.id] }

    func task() async throws -> WatchValue {
        let value = try await client.ownerRead(ticketPath, project: ticket.project)
        let task = value["task"].fields.isEmpty ? value : value["task"]
        guard
            task["id"].string.opaqueID == ticket.id.opaqueID,
            task["project_id"].string.opaqueID == ticket.project.opaqueID
        else { throw ClientError.stale }
        return task
    }

    func scope() async throws -> InstallationScope { try await client.currentScope() }

    func direction() async throws -> String {
        try await TicketDirections.read(for: ticket, using: client)
    }

    func history(cursor: String? = nil) async throws -> WorkReviewPage {
        let args = [.init(name: "task_id", value: ticket.id), .init(name: "limit", value: "80")] + pageArgs(cursor)
        let value = try await client.ownerRead(project + ["history"], project: ticket.project, arguments: args)
        return try WorkReviewPage(value, key: "events")
    }

    func attachments(cursor: String? = nil) async throws -> WorkReviewPage {
        let args = [.init(name: "limit", value: "80")] + pageArgs(cursor)
        let value = try await client.ownerRead(ticketPath + ["attachments"], project: ticket.project, arguments: args)
        let key = value["attachments"] == .null ? "items" : "attachments"
        return try WorkReviewPage(value, key: key)
    }

    func review(_ id: String, manifest: String) async throws -> WorkReviewRequest {
        let value = try await client.ownerRead(project + ["review-requests", id], project: ticket.project)
        let record = value["review_request"].fields.isEmpty ? value : value["review_request"]
        guard let request = WorkReviewRequest(record, ticket: ticket, manifest: manifest),
              request.id == id.opaqueID else { throw ClientError.stale }
        return request
    }

    func reviewContext(_ request: WorkReviewRequest) async throws -> WatchValue {
        let selectors = ["task_id": ticket.id, "target_manifest_id": request.manifest.rawValue, "gate": request.gate]
        let args = selectors.sorted(by: { $0.key < $1.key }).map(URLQueryItem.init)
        let value = try await client.ownerRead(project + ["review-requests", request.id.rawValue, "context"],
                                               project: ticket.project, arguments: args)
        guard let fresh = WorkReviewRequest(value["review_request"], ticket: ticket, manifest: request.manifest.rawValue),
              fresh.id == request.id, fresh.gate == request.gate,
              value["target_manifest"]["id"].string.opaqueID == request.manifest
        else { throw ClientError.stale }
        return value
    }

    func sourceExecution(_ id: String) async throws -> WatchValue {
        let args: [URLQueryItem] = [.init(name: "project_id", value: ticket.project), .init(name: "execution_id", value: id)]
        let value = try await client.ownerRead(["v1", "queries", "source_execution_get"],
                                               project: ticket.project, arguments: args)
        let record = value["execution"].fields.isEmpty ? value : value["execution"]
        guard record["id"].string.opaqueID == id.opaqueID,
              record["project_id"].string.opaqueID == ticket.project.opaqueID,
              record["task_id"].string.opaqueID == ticket.id.opaqueID else { throw ClientError.stale }
        return record
    }

    func reviewerPage(cursor: String? = nil) async throws -> WorkReviewPage {
        let args = [.init(name: "limit", value: "60")] + pageArgs(cursor)
        let value = try await client.ownerRead(project + ["sessions"], project: ticket.project, arguments: args)
        return try WorkReviewPage(value, key: "sessions")
    }

    func attachedSessions() async throws -> [WorkReviewRecord] {
        let args: [URLQueryItem] = [.init(name: "task_id", value: ticket.id)]
        let value = try await client.ownerRead(project + ["sessions"], project: ticket.project, arguments: args)
        return try value.requireArray("sessions").compactMap(WorkReviewRecord.init).filter {
            $0.raw["project_id"].string.opaqueID == ticket.project.opaqueID
        }
    }

    private func pageArgs(_ cursor: String?) -> [URLQueryItem] {
        cursor.map { [.init(name: "cursor", value: $0)] } ?? []
    }
}

struct WorkReviewPage: Sendable {
    let rows: [WatchValue]
    let next: String?

    init(_ value: WatchValue, key: String) throws {
        rows = try value.requireArray(key)
        next = value["has_more"].bool == false ? nil : value["next_cursor"].string
    }
}

extension WorkReviewRead {
    func policy() async throws -> WatchValue {
        try await client.ownerRead(project + ["policy"], project: ticket.project,
                                   arguments: [.init(name: "task_id", value: ticket.id)])
    }

    func allArtifacts() async throws -> [WorkArtifact] {
        var cursor: String?
        var artifacts: [WorkArtifact] = []
        var seen = Set<String>()
        repeat {
            let page = try await attachments(cursor: cursor)
            artifacts.append(contentsOf: page.rows.compactMap { WorkArtifact($0, for: ticket) })
            guard page.next.map({ seen.insert($0).inserted }) != false else { throw ClientError.invalidResponse }
            cursor = page.next
        } while cursor != nil
        return artifacts
    }
}
