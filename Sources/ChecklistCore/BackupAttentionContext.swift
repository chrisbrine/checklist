import Foundation
import GRDB

extension CommandRouter {
    func backupAttentionForNeedsYou(_ db: Database) throws -> JSON? {
        guard let failure = try backupMissingAttachmentAttention(db), failure["dismissal"] == nil else { return nil }
        return try readSnapshotCache.backupAttention(db) {
            var attention = failure
            let projects = try jsonString(records(db,type:"project").compactMap { $0["id"] as? String })
            if let request = try backupAttentionContext(db, attention: attention, projects: projects, type: "request") {
                attention["request_id"] = request["id"] as String
                if (request["open_request"] as Int) == 1 {attention["request_is_open"] = true}
                if (request["visible_request"] as Int) == 1 {attention["needs_you_request_id"] = request["id"] as String}
            } else if let note = try backupAttentionContext(db, attention: attention, projects: projects, type: "message") {
                attention["note_id"] = note["id"] as String
                attention["note_project_id"] = note["project_id"] as String
            }
            return attention
        }
    }

    private func backupAttentionContext(_ db: Database, attention: JSON, projects: String, type: String) throws -> Row? {
        guard let project = attention["project_id"] as? String,
              let attachment = attention["attachment_id"] as? String else { return nil }
        let task = attention["task_id"] as? String ?? ""
        let projectName = attention["project_name"] as? String ?? ""
        let file = attention["attachment_name"] as? String ?? ""
        let ticket = attention["ticket_key"] as? String ?? ""
        let request = type == "request"
        let description = request
            ? "COALESCE(json_extract(r.data,'$.title'),'') || ' ' || COALESCE(json_extract(r.data,'$.explanation'),'') || ' ' || COALESCE(json_extract(r.data,'$.questions'),'') || ' ' || COALESCE(json_extract(r.data,'$.file_requests'),'')"
            : "COALESCE(json_extract(r.data,'$.body'),'')"
        let authoredByAgent = request
            ? "COALESCE(json_extract(r.data,'$.requester_session_id'),'human') NOT IN ('human','system')"
            : "json_extract(r.data,'$.origin')='agent' AND COALESCE(json_extract(r.data,'$.kind'),'note')<>'retraction'"
        let exactTarget = request ? "r.project_id=:project AND json_extract(r.data,'$.target_attachment_id') COLLATE BINARY=:attachment" : "0"
        let permitsLegacyMatch = request ? "json_extract(r.data,'$.target_attachment_id') IS NULL" : "1"
        let openRequest = request
            ? "COALESCE(json_extract(r.data,'$.state'),'pending') NOT IN ('answered','canceled','\(LegacyStoredValue.canceled)','superseded','resolved')" : "0"
        let visibleRequest = request
            ? "(\(openRequest)) AND COALESCE(json_extract(p.data,'$.archived'),0)=0 AND COALESCE(json_extract(r.data,'$.owner_snoozed'),0)=0" : "0"
        // Legacy reports can cite the failure from another project. Require
        // backup/missing context and a literal attachment or project + ticket
        // reference before treating a request as the same issue.
        let sql = """
            SELECT id,project_id,target_task_id,description,exact_target,open_request,visible_request FROM (
              SELECT r.id,r.project_id,json_extract(r.data,'$.task_id') target_task_id,\(description) description,
                     (\(exactTarget)) exact_target,(\(openRequest)) open_request,(\(visibleRequest)) visible_request,r.rowid
              FROM json_each(:projects) scope
              CROSS JOIN records p ON p.id=CAST(scope.value AS TEXT)
              CROSS JOIN records r INDEXED BY records_scope ON r.project_id=p.id AND r.type=:type
              WHERE (\(authoredByAgent)) AND ((\(exactTarget)) OR (\(permitsLegacyMatch)))
            ) WHERE exact_target OR (
                instr(lower(description),'backup')>0 AND instr(lower(description),'missing')>0
                AND (checklist_contains(description,:attachment) OR (
                    ((:task<>'' AND project_id=:project AND target_task_id COLLATE BINARY=:task)
                     OR (:projectName<>'' AND checklist_contains(description,:projectName)))
                    AND ((:file<>'' AND checklist_contains(description,:file))
                         OR (:ticket<>'' AND checklist_contains(description,:ticket)))
                ))
            )
            ORDER BY visible_request DESC,open_request DESC,exact_target DESC,rowid DESC
            """
        let arguments: StatementArguments = ["projects":projects,"type":type,"project":project,"attachment":attachment,"task":task,
                                              "projectName":projectName,"file":file,"ticket":ticket]
        let attachmentMatcher = try backupContextMatcher(attachment)
        let ticketMatcher = try backupContextMatcher(ticket)
        let projectMatcher = try backupContextMatcher(projectName)
        let fileMatcher = try backupContextMatcher(file)
        var siblingFiles: [String]?
        let candidates = try Row.fetchCursor(db,sql:sql,arguments:arguments)
        while let row = try candidates.next() {
            if (row["exact_target"] as Int) == 1 { return row.copy() }
            let body = row["description"] as String
            let range = NSRange(body.startIndex...,in:body)
            if attachmentMatcher?.firstMatch(in:body,range:range) != nil {return row.copy()}
            let sameTicket = !task.isEmpty && (row["project_id"] as String) == project && (row["target_task_id"] as String?) == task
            guard sameTicket || projectMatcher?.firstMatch(in:body,range:range) != nil else {continue}
            let namesFile = fileMatcher?.firstMatch(in:body,range:range) != nil
            let namesTicket = sameTicket || ticketMatcher?.firstMatch(in:body,range:range) != nil
            if !namesFile && !namesTicket {continue}
            if siblingFiles == nil {
                siblingFiles = try String.fetchAll(db,sql:"""
                    SELECT json_extract(data,'$.name') FROM records WHERE project_id=? AND type='attachment'
                      AND id<>? AND json_extract(data,'$.task_id') COLLATE BINARY=? AND json_extract(data,'$.mode')='managed'
                      AND json_type(data,'$.name')='text'
                    """,arguments:[project,attachment,task])
            }
            let siblings = siblingFiles ?? []
            // An older report with this exact file name can stand on its own.
            // Ticket-level wording cannot hide a new file when the report
            // names a different file attached to that same ticket.
            if namesFile && !siblings.contains(where: { $0.caseInsensitiveCompare(file) == .orderedSame }) {return row.copy()}
            if !namesFile, namesTicket, try !siblings.contains(where: { sibling in
                try backupContextMatcher(sibling)?.firstMatch(in:body,range:range) != nil
            }) {return row.copy()}
        }
        return nil
    }

    private func backupContextMatcher(_ literal: String) throws -> NSRegularExpression? {
        guard !literal.isEmpty else {return nil}
        let pattern = "(?<![\\p{L}\\p{N}_.-])" + NSRegularExpression.escapedPattern(for:literal) + "(?![\\p{L}\\p{N}_-]|\\.[\\p{L}\\p{N}])"
        return try NSRegularExpression(pattern:pattern,options:[.caseInsensitive])
    }
}
