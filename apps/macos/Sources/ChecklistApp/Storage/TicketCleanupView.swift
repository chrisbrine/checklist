import ChecklistOwner
import ChecklistTransport

package enum TicketStorageIntent {
    package static func job(project: String, ticket: String, observed: WatchValue, retry: Bool) throws -> StorageIntent {
        guard observed["project_id"].string.opaqueID == project.opaqueID,
              observed["task_id"].string.opaqueID == ticket.opaqueID,
              let id = observed["id"].string, let revision = observed["revision"].integer,
              retry ? observed["state"].string == "suspended" : observed["can_cancel_remaining"].bool == true else {
            throw ClientError.stale
        }
        let check = StorageIntent.Check(path: ["v1", "queries", "cleanup_job_get"],
                                       query: ["project_id": project, "cleanup_job_id": id],
                                       field: ["revision"], value: .integer(revision))
        return try StorageIntent(retry ? "cleanup_job_retry" : "cleanup_job_cancel", project: project, key: id,
                                 fields: ["cleanup_job_id": .string(id), "expected_revision": .integer(revision)], check: check)
    }

    package static func undo(project: String, ticket: String, observed: WatchValue) throws -> StorageIntent {
        guard observed["id"].string.opaqueID == ticket.opaqueID, observed["archived"].bool == true,
              let revision = observed["revision"].integer else { throw ClientError.stale }
        let check = StorageIntent.Check(path: ["v1", "projects", project, "tickets", ticket],
                                       field: ["revision"], value: .integer(revision))
        return try StorageIntent("task_archive", project: project, key: ticket,
                                 fields: ["task_id": .string(ticket), "expected_revision": .integer(revision),
                                          "action": .string("unarchive"), "undo": .boolean(true)], check: check)
    }
}
