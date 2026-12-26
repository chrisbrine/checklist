import ChecklistOwner
import Foundation

package struct RequestTarget: Codable, Hashable, Sendable {
    package let project, request: OpaqueID
    package let review: OpaqueID?

    package init(project: OpaqueID, request: OpaqueID, review: OpaqueID? = nil) {
        (self.project, self.request, self.review) = (project, request, review)
    }

    init(_ entry: InboxEntry) {
        project = (entry.id.project ?? "").opaqueID
        request = (entry.record["request_id"].string ?? entry.id.id).opaqueID
        review = entry.id.kind == .review ? entry.id.id.opaqueID : entry.record["review_request_id"].string.opaqueID
    }

    func record(_ client: ChecklistClient) async throws -> WatchValue {
        let reply = try await client.ownerRead(["v1", "projects", project.rawValue, "requests", request.rawValue],
                                               project: project.rawValue)
        let row = reply["request"] == .null ? reply : reply["request"]
        guard row["id"].string.opaqueID == request, row["project_id"].string.opaqueID == project else {
            throw WatchIssue.changed
        }
        return row
    }

    func entry(_ row: WatchValue) throws -> InboxEntry {
        var fields = row.fields
        fields["kind"] = .string("request")
        fields["project_name"] = .string(row.text("project_name") ?? project.rawValue)
        fields["title"] = .string(row.text("title") ?? "Request")
        let closed = ["answered", "canceled", "cancelled"].contains(row["state"].string ?? "")
        fields["status"] = .string(closed ? "answered" : (row["owner_snoozed"].bool == true ? "snoozed" : "open"))
        return try InboxEntry(.object(fields))
    }

    func read(_ client: ChecklistClient, entry selected: InboxEntry? = nil) async throws -> OwnerRequest {
        let row = try await record(client)
        let entry = try selected ?? self.entry(row)
        guard entry.taskID == nil || entry.taskID.opaqueID == row["task_id"].string.opaqueID,
              entry.id.kind != .review || entry.id.id.opaqueID == row["review_request_id"].string.opaqueID else {
            throw WatchIssue.changed
        }
        let review: WatchValue
        if entry.status != .answered, let id = row["review_request_id"].string {
            review = try await client.ownerRead(["v1", "projects", project.rawValue, "review-requests", id, "context"],
                                                project: project.rawValue)
        } else {
            review = .null
        }
        return try OwnerRequest(entry: entry, request: row, review: review)
    }
}
