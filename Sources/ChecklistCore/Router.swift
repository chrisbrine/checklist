import ChecklistDomain
import Foundation
import ChecklistProviders
import GRDB

extension CommandRouter {
    private func baseServiceInfo(_ caller: Caller) -> JSON {
        var callerInfo: JSON = ["session_id":caller.sessionID ?? "","role":caller.role,"installation":caller.installation,
                                "orchestrated_triage":NSNull()]
        if caller.role == "worker", caller.sessionID?.isEmpty != false {
            callerInfo["thread_binding"] = ["state":"unbound","reason":"native_thread_identity_unavailable",
                "message":"This worker connection is not bound to a native thread because no supported native thread identity has been verified. Thread-scoped tools and pending notes are unavailable. Codex MCP can supply its host-authored tools/call _meta.threadId; a signed host or project folder alone does not identify a conversation."]
        }
        return ["session_id":caller.sessionID ?? "","caller":callerInfo,"name":"Checklist",
            "version":ChecklistBuildVersion.current.version,"build_id":ChecklistBuildVersion.current.buildID,
            "build_number":ChecklistBuildVersion.current.buildNumber,"store_incarnation":incarnation,"role":caller.role,
            "project_ids":caller.projectIDs,"capabilities":["durable_store","project_isolation","pickup_inbox","named_contacts",
                "human_requests","managed_attachments","scope_reservations","captured_source_review","triage_batches","phase_triages",
                "triage_orchestration","typed_relations","policy_reconciliation","request_revisions"],
            "provider_plugins":providerPlugins.summaries,"native_push":false,"native_push_status":NativeCommunicationRoutes.summary,
            "native_routes":NativeCommunicationRoutes.serviceInfo,"native_reply_listener":nativeReplyListenerStatus.serviceInfo,
            "busy_periods":ServiceHoldWatchdog.shared.status,
            "unsupported":["automatic_model_launch","native_idle_push","MCP_events"]]
    }

    /// This diagnostic exposes process state while the unbound reader restarts.
    func unboundServiceInfo(_ caller: Caller) -> JSON {
        var info = baseServiceInfo(caller)
        info["read_state"] = "reader_opening"
        return info
    }

    func dispatch(_ db: Database, method: String, p: JSON, c: Caller) throws -> JSON {
        // A purged id remains readable for references but never becomes writable again.
        if !Self.readMethods.contains(method),let tid = p["task_id"] as? String,let pid = p["project_id"] as? String,
           let ticket = try? scoped(db,tid,pid,type:"task"),bool(ticket,"purged") {
            throw CoreError("TICKET_PURGED","This ticket was permanently removed. Its remaining reference cannot be edited or restored.")
        }
        switch method {
        case "checklist_orchestrator_get": return try orchestratorSettings(db,c)
        case "checklist_orchestrator_set": return try setOrchestrator(db,p,c)
        case "orchestrator_designation_apply_answer": return try applyOrchestratorAnswer(db,p,c)
        case "service_info":
            var info = baseServiceInfo(c)
            info["project_ids"] = try effectiveProjectIDs(db,c)
            var callerInfo = info["caller"] as? JSON ?? [:]
            if try orchestratorGrant(db,c) != nil {callerInfo["checklist_orchestrator"] = true}
            // A workspace-less connection must select its project explicitly. Never
            // substitute the app selection or the service working directory.
            let boundProject: String?
            if p["project_id"] != nil {
                boundProject = try scope(db, p, c)
            } else if c.role == "worker", let workspace = c.workspace {
                // CL-423 review b574daee: this implicit lookup is advisory. A caller that fails the
                // project-scope guard (stale execution domain, unregistered session, quarantine) still
                // gets service_info, with orchestrated_triage null.
                let matches = ((try? projects(db, c)) ?? []).filter {
                    guard let root = $0["root_path"] as? String, !root.isEmpty else { return false }
                    return containsPath(root, canonical(workspace))
                }
                boundProject = matches.count == 1 ? try? scope(db, ["project_id": matches[0]["id"]!], c) : nil
            } else { boundProject = nil }
            if let pid = boundProject, let triage = try? callerOrchestratedTriage(db, project: pid, caller: c) {
                var orchestrated: JSON = ["triage_id": triage["id"] ?? NSNull(), "key": triage["key"] ?? NSNull(), "name": triage["name"] ?? NSNull()]
                // CL-461: a reconnected conversation sees at once that its binding needs an explicit resume.
                // The command is only shown, never run here; resume stays the verified conversation's own action.
                let connection = (try? groupProjection(db, triage, fields: ["orchestration_connection"]))?["orchestration_connection"] as? String
                orchestrated["orchestration_connection"] = connection ?? NSNull()
                orchestrated["expected_revision"] = triage["revision"] ?? NSNull()
                if connection == "recovery_required" {
                    let orchestration = triage["orchestration"] as? JSON ?? [:]
                    let session = c.sessionID.flatMap { try? scoped(db, $0, pid, type: "session") }
                    let resumable = (session.flatMap { try? resumedTriageClosure(db, orchestration, $0, pid) }) != nil
                    orchestrated["resume_available"] = resumable
                    orchestrated["resume_command"] = resumable ? ["method": "triage_orchestrate", "arguments": [
                        "project_id": pid, "triage_id": triage["id"] ?? NSNull(), "expected_revision": triage["revision"] ?? NSNull(),
                        "action": "resume", "reason": "Continue this conversation's orchestration after reconnecting."] as JSON] as JSON : NSNull()
                    orchestrated["recovery_step"] = resumable
                        ? "Send resume_command with a new UUID as command_id. Until then, default-route notes of member tickets do not reach this conversation."
                        : "This conversation has no verified resumption of the recorded orchestrator process. The owner may finish the orchestration, or another eligible conversation may take it over with a reason."
                }
                callerInfo["orchestrated_triage"] = orchestrated
            }
            info["caller"] = callerInfo
            info["native_recovery"] = try nativeResumptionRecovery(db,caller:c,projects:c.projectIDs)
            if c.isOwner {
                info["backup_capacity_attention"] = try backupCapacityAttention(db) as Any? ?? NSNull()
                info["backup_missing_attachment_attention"] = try backupAttentionForNeedsYou(db) as Any? ?? NSNull()
            }
            if let version = readSnapshotCache.readVersion(db) {info["read_version"] = version}
            return info
        case "tool_catalog": return ["tools":toolCatalog(c)]
        case "changes_wait":
            let scope = try authorizationScope(db,c)
            let old = try cursorSequence(db,p,caller:c,scope:scope)
            let latest: Int
            if c.isOwner { latest = try Int.fetchOne(db,sql:"SELECT COALESCE(MAX(seq),0) FROM events") ?? 0 }
            else if c.projectIDs.isEmpty { latest = 0 }
            else { latest = try Int.fetchOne(db,sql:"SELECT COALESCE(MAX(seq),0) FROM events WHERE project_id IN (" + c.projectIDs.map {_ in "?"}.joined(separator:",") + ")",arguments:StatementArguments(c.projectIDs)) ?? 0 }
            var result: JSON = ["changed":old != latest,"event_cursor":old == latest ? (p["cursor"] as? String ?? "") : try cursor(db,caller:c,scope:scope)]
            if try ownerChangeCoverageRequested(p,c) { result["coverage"] = try ticketChangeCoverage(db,after:old,through:latest) }
            return result
        case "delivery_pending", "delivery_record", "native_reply_record": return try bridge(db,p,c,method)
        case "delivery_host_status": return try deliveryHostStatus(db,p,c)
        case "snapshot": try owner(c); return try snapshot(db,c:c)
        case "diagnostics_summary": return try diagnosticsSummary(db,p,c)
        case "storage_status": return try storageStatus(db,caller:c)
        case "backup_attention_dismiss": return try dismissBackupAttention(db,params:p,caller:c)
        // An archived project leaves the ordinary project list; include_archived lists it for a restore.
        case "project_list", "assistant_projects": return ["projects":try projects(db,c).filter { bool(p,"include_archived") || !bool($0,"archived") }]
        case "project_resolve":
            let path = canonical(try text(p,"workspace_path")); let available = try projects(db,c)
            let matches = available.filter { if let root = $0["root_path"] as? String, !root.isEmpty { return containsPath(root,path) }; return false }
            guard c.isOwner || c.workspace.map({ canonical($0) == path }) == true else { throw CoreError("ROOT_MISMATCH","The requested path is not the connection's actual workspace.") }
            return ["state":matches.count == 1 ? "registered" : (matches.isEmpty ? "unregistered" : "ambiguous"),"projects":matches]
        case "project_icon_import", "project_icon_clear": return try projectIcon(db,p,c,method)
        case "project_create": return try projectCreate(db,p,c)
        case "project_settings_save": return try projectSettingsSave(db,p,c)
        case "project_edit", "project_archive": return try projectEdit(db,p,c,method)
        case "project_settings_get", "policy_get", "taxonomy_get":
            let pid = try scope(db,p,c); let project = try record(db,pid,type:"project")
            if method == "policy_get",p["revision"] != nil { return ["policy":try policyAtRevision(db,projectID:pid,revision:int(p,"revision")),"revision":int(p,"revision")] }
            if method == "taxonomy_get" {
                if p["revision"] != nil,int(p,"revision") != int(project,"taxonomy_revision",default:1) {
                    guard let snapshot = try records(db,type:"taxonomy_revision",project:pid).first(where:{int($0,"taxonomy_revision") == int(p,"revision")}) else { throw CoreError("NOT_FOUND","This taxonomy revision is unavailable.") };return snapshot
                }
                return ["revision":project["taxonomy_revision"] ?? 1,"statuses":try records(db,type:"status",project:pid),"tags":try records(db,type:"tag",project:pid)]
            }
            if method == "policy_get" {
                let kind = p["task_id"] != nil ? try task(db,p,pid)["kind"] as? String ?? "work" : ""
                return ["policy":effectivePolicy(project["policy"] as? JSON ?? [:],kind:kind),"revision":project["policy_revision"] ?? 1]
            }
            return projectProjection(project,caller:c)
        case "policy_preview", "policy_propose", "policy_apply", "policy_acknowledge": return try policyCommand(db,p,c,method)
        case "status_create", "status_edit", "tag_create", "tag_edit", "status_retire", "tag_retire": return try taxonomyWrite(db,p,c,method)
        case "task_create": return try taskCreate(db,p,c)
        case "task_edit": return try taskEdit(db,p,c)
        case "task_bulk_edit": return try taskBulkEdit(db,p,c)
        case "task_bulk_undo": return try taskBulkUndo(db,p,c)
        case "task_get", "task_context":
            // Owner-only selected modes resolve the internal task's project in
            // their scoped reader; default context/task_get retain explicit scope.
            if method == "task_context", ["ui", "ui_records", "ui_history"].contains(p["detail_level"] as? String ?? "") {
                return try taskContext(db,p,c)
            }
            let completionRequested = method == "task_get" ? try ownerCompletionEligibilityRequested(p,caller:c) : false
            let pid = try scope(db,p,c); let t = try task(db,p,pid)
            if method == "task_get" {
                var projected = try taskProjection(db,t)
                if completionRequested { projected["completion_eligibility"] = try completionPreview(db,task:t,caller:c) }
                return projected
            }
            return try taskContext(db,p,c)
        case "task_list": return try taskPage(db,p,c)
        case "workspace_page": return try workspacePage(db,p,c)
        case "task_transition": return try taskTransition(db,p,c)
        case "review_prepare": return try prepareAgentReview(db,p,c)
        case "codex_thread_start": return try codexThreadStart(db,p,c)
        case "review_context": return try agentReviewContext(db,p,c)
        case "review_evidence_add": return try addAgentReviewEvidence(db,p,c)
        case "source_execution_get": return try sourceExecutionGet(db,p,c)
        case "review_batch_inputs": return try reviewBatchInputs(db,p,c)
        case "batch_prepare": return try batchPrepare(db,p,c)
        case "batch_claim": return try batchClaim(db,p,c)
        case "batch_discard": return try batchDiscard(db,p,c)
        case "batch_release": return try batchRelease(db,p,c)
        case "batch_get", "batch_list": return try batchRead(db,p,c,method)
        case "batch_submit", "batch_review_record": return try batchWork(db,p,c,method)
        case "batch_complete_passing": return try batchCompletePassing(db,p,c)
        case "batch_retriage_remaining": return try batchRetriageRemaining(db,p,c)
        case "triage_orchestrate": return try triageOrchestrate(db,p,c)
        case "triage_transition": return try triageTransition(db,p,c)
        case "task_archive": return try taskArchive(db,p,c)
        case "task_purge_preview": return try taskPurgePreview(db,p,c)
        case "task_purge": return try taskPurge(db,p,c)
        case "connection_revoke", "connection_allow": return try ownerConversationAccess(db,p,c,method)
        case "session_register", "session_update": return try sessionWrite(db,p,c,method)
        case "session_attach_task": return try attachSessionToTask(db,p,c)
        case "session_list": return try taskSessionList(db,p,c)
        case "review_request": return try reviewRequest(db,p,c)
        case "finding_waive": return try findingWaive(db,p,c)
        case "finding_severity_set": return try findingSeveritySet(db,p,c)
        case "review_draft_save": return try reviewDraftSave(db,p,c)
        case "review_draft_submit": return try reviewDraftSubmit(db,p,c)
        case "release_set_complete": return try releaseSetComplete(db,p,c)
        case "work_scope_adjust", "work_delegate", "work_child_accept", "work_handoff_offer", "work_handoff_accept", "work_takeover": return try workAuthority(db,p,c,method)
        case "source_review_execute": return try sourceReviewExecute(db,p,c)
        case "task_link": return try taskLink(db,p,c)
        case "relation_list": return try relationRead(db,p,c)
        case "relation_import": return try relationImport(db,p,c)
        case "work_health_get", "work_health_respond": return try workHealthCommand(db,p,c,method)
        case "work_claim", "work_checkpoint", "work_release", "work_submit", "review_record", "task_complete", "work_recover": return try work(db,p,c,method)
        case "direction_waive": return try directionWaive(db,p,c)
        case "message_mentions_prepare": return try ordinaryMentionPrepareCommand(db,p,c)
        case "message_send", "agent_message_send", "message_ack": return try messageWrite(db,p,c,method)
        case "codex_hook_pickup": return try codexHookPickup(db,p,c)
        case "codex_hook_confirm": return try codexHookConfirm(db,p,c)
        case "session_inbox", "assistant_inbox": return try inbox(db,p,c)
        case "message_delivery_list": return try messageDeliveryList(db,p,c)
        case "history_list": return try history(db,p,c)
        case "profile_create", "profile_edit", "profile_archive": return try profileWrite(db,p,c,method)
        case "agent_resolve": return try resolve(db,p,c)
        case "backup_retention_apply_answer": return try backupRetentionApplyAnswer(db,p,c)
        case "backup_retention_status": return try backupRetentionStatus(db,p,c)
        case "human_request_create", "human_request_answer", "human_request_cancel", "human_request_revise", "human_request_snooze": return try requestWrite(db,p,c,method)
        case "epic_create", "triage_create", "epic_edit", "triage_edit", "group_edit", "group_membership": return try groupWrite(db,p,c,method)
        case "epic_delete": return try epicDelete(db,p,c)
        case "epic_list", "triage_list": return try groupList(db,p,c,method)
        case "archive_storage_settings": return try archiveStorageSettingsCommand(db,p,c)
        case "ticket_cleanup_receipts": return try ticketCleanupRead(db,p,c,method)
        case "cleanup_job_list","cleanup_job_get","cleanup_job_cancel","cleanup_job_retry": return try archiveCleanupJobCommand(db,p,c,method)
        case "attachment_read_release": return try releaseAttachmentRead(db,p,c)
        case "attachment_add", "attachment_update": return try attachmentWrite(db,p,c,method)
        case "attachment_missing_list": return try listMissingAttachmentOriginals(db,p,c)
        case "attachment_missing_settle": return try settleMissingAttachmentOriginal(db,p,c)
        case "storage_missing_list": return try listMissingManagedFiles(db,p,c)
        case "storage_missing_settle": return try settleMissingManagedFile(db,p,c)
        case "attachment_list", "attachment_read", "attachment_cleanup_preview": return try attachmentRead(db,p,c,method)
        case "import_preview", "import_commit", "import_rollback", "import_receipt_get": throw CoreError("STORAGE_BOUNDARY_REQUIRED","Project import runs through the prepared transfer boundary.")
        case "export_project": return try exportProject(db,p,c)
        case "restore_preview", "restore_create": throw CoreError("STORAGE_BOUNDARY_REQUIRED","Restore runs through the trusted storage boundary.")
        case "backup_create": throw CoreError("STORAGE_BOUNDARY_REQUIRED","Backup runs through the storage admission boundary before a domain transaction.")
        default: throw CoreError("UNSUPPORTED_METHOD","\(method) is not implemented in this build. No action was performed.")
        }
    }
    func projects(_ db: Database, _ c: Caller) throws -> [JSON] {
        let unrestrictedProjects = c.isOwner ? true : try orchestratorGrant(db,c) != nil
        return try records(db,type:"project").filter { project in
            guard !unrestrictedProjects else {return true}
            let id = project["id"] as? String ?? ""
            return c.projectIDs.contains(id) && (c.role != "assistant" || c.assistantGrants[id]?["read"] == true)
        }.map {projectProjection($0,caller:c)}
    }
    func snapshot(_ db: Database,c: Caller) throws -> JSON {
        var result: JSON = [:]
        let taskRows = try records(db,type:"task")
        let projection = try SnapshotReadProjection(router:self,database:db,tasks:taskRows)
        var pp = try projects(db,c)
        for i in pp.indices {
            let id = try StoredRecord(pp[i], family: "project").string("id")
            pp[i]["statuses"] = (projection.collections["status"] ?? []).filter { row in guard let pid = row["project_id"] as? String else { return false }; return SnapshotRecordIdentity(pid) == SnapshotRecordIdentity(id) }
            pp[i]["tags"] = (projection.collections["tag"] ?? []).filter { row in guard let pid = row["project_id"] as? String else { return false }; return SnapshotRecordIdentity(pid) == SnapshotRecordIdentity(id) }
        }
        result["projects"] = pp
        result["tasks"] = try taskRows.map {try projection.project(self,database:db,task:$0)}
        for (name,type) in [("statuses","status"),("tags","tag"),("profiles","profile"),("sessions","session"),("requests","request"),("groups","group"),("attachments","attachment"),("attempts","attempt"),("reviews","review"),("findings","finding"),("finding_resolutions","finding_resolution"),("review_requests","review_request"),("manifests","manifest"),("relations","relation"),("task_aliases","task_alias"),("source_executions","source_execution"),("batches","batch")] { result[name] = try (projection.collections[type] ?? records(db,type:type)).map { row -> JSON in var row = row; row.removeValue(forKey:"token_hash"); row.removeValue(forKey:"incarnation"); return row } }
        result["task_sessions"] = try records(db,type:"task_session").map {try taskSessionProjection(db,$0)}
        result["connections"] = result["sessions"]
        let groups = try (result["groups"] as? [JSON] ?? []).map {try groupProjection(db,$0)};result["groups"] = groups
        result["triages"] = groups.filter { $0["kind"] as? String == "triage" }; result["epics"] = groups.filter { $0["kind"] as? String == "epic" }
        result["messages"] = try SnapshotMessageProjection.hydrate(records(db,type:"message"), loadDeliveries: { try records(db,type:"delivery").map {try deliveryReceiptProjection(db,$0)} })
        result["events"] = try Row.fetchAll(db,sql:"SELECT id,project_id,entity_id,actor,kind,occurred_at,data FROM events WHERE kind<>? ORDER BY seq DESC LIMIT 200",arguments:[MediaRoundDeletionHistory.redactedEventKind]).map { row -> JSON in ["id":row["id"] as String,"project_id":row["project_id"] as String? ?? "","entity_id":row["entity_id"] as String? ?? "","actor":row["actor"] as String,"kind":row["kind"] as String,"occurred_at":row["occurred_at"] as String,"data":jsonObject(row["data"])] }
        result["service"] = try dispatch(db,method:"service_info",p:[:],c:c)
        return result
    }
    func taskProjection(_ db: Database,_ task: JSON) throws -> JSON {
        let status = try? record(db,task["status_id"] as? String ?? "",type:"status")
        let tags = try records(db,type:"tag",project:task["project_id"] as? String).filter {strings(task,"tag_ids").contains($0["id"] as? String ?? "")}
        var value = assembledTaskProjection(task,status:status,activeAttention:try taskActiveAttention(db,task),tags:tags,relation:try relationTaskProjection(db,task:task))
        value["work_health"] = try workHealthView(db,task:task)
        return try withStatusReason(db,task:value)
    }
    func assembledTaskProjection(_ task: JSON, status: JSON?, activeAttention: Bool, tags: [JSON], relation: JSON) -> JSON {
        var t = task
        t["needs_epic"] = !bool(task,"purged") && (task["epic_id"] as? String ?? "").trimmingCharacters(in:.whitespacesAndNewlines).isEmpty
        if let status {t["status_name"] = status["name"];t["status_category"] = status["category"];t["status"] = status["name"]}
        // Advisory handling context, not an Active membership/count flag (CL-215).
        t["active_attention"] = activeAttention;t["body"] = t["brief"];t["assignee"] = t["planned_assignee"];t["tags"] = tags
        for (key,value) in relation {t[key] = value}
        return t
    }

    func projectCreate(_ db: Database,_ p: JSON,_ c: Caller) throws -> JSON {
        guard c.isOwner else { throw CoreError("FORBIDDEN","Native workers create projects through the service's verified workspace transaction.") }
        return try insertProject(db,p,c)
    }
    // Creation authority is checked by the owner route or the verified native
    // workspace transaction, never by caller-supplied project/role parameters.
    func insertProject(_ db: Database,_ p: JSON,_ c: Caller) throws -> JSON {
        let name = try text(p,"name",max:200); let prefix = (p["key_prefix"] as? String ?? "TASK").uppercased()
        guard prefix.range(of:"^[A-Z][A-Z0-9]{0,11}$",options:.regularExpression) != nil else { throw CoreError("INVALID_INPUT","Use a short letter/number ticket prefix.") }
        let path = (p["root_path"] as? String).map(canonical) ?? ""
        if !path.isEmpty {
            var isDirectory: ObjCBool = false; guard FileManager.default.fileExists(atPath:path,isDirectory:&isDirectory), isDirectory.boolValue else { throw CoreError("FILE_ACCESS_REQUIRED","Choose an existing project directory.") }
            for project in try records(db,type:"project") { if let old = project["root_path"] as? String,!old.isEmpty,(containsPath(old,path) || containsPath(path,old)) { throw CoreError("ROOT_OVERLAP","This directory overlaps an enrolled writable project.") } }
        }
        let id = uuid(); let time = now()
        let value: JSON = ["id":id,"project_id":id,"name":name,"key_prefix":prefix,"root_path":path,"icon":p["icon"] ?? "checklist","accent":p["accent"] ?? "blue","revision":1,"policy_revision":1,"policy":try normalizedPolicy([:]),"settings_revision":1,"context_revision":1,"taxonomy_revision":1,"capture_defaults":defaultCaptureSettings(),"default_view":["group_by":"status","order_by":"manual"],"alert_override":"inherit","next_number":1,"next_triage_number":1,"next_epic_number":1,"archived":false,"created_at":time,"updated_at":time]
        try save(db,value,type:"project"); _ = try retainPolicy(db,project:value)
        for (index,item) in [("Queued","queued","gray"),("In progress","active","blue"),("Review","review","purple"),("Blocked","blocked","orange"),("Parked","parked","gray"),("Done","done","green"),("Canceled","canceled","gray")].enumerated() {
            try save(db,["id":uuid(),"project_id":id,"name":item.0,"category":item.1,"color":item.2,"sort_order":index,"revision":1,"retired":false],type:"status")
        }
        try event(db,caller:c,project:id,entity:id,kind:"project_created",data:["name":name,"origin":c.isOwner ? "human_ui":"agent"]); return value
    }
    func projectEdit(_ db: Database,_ p: JSON,_ c: Caller,_ method: String) throws -> JSON {
        // Restoring must reach an archived project; owner edits keep their original non-write scope.
        let pid = try scope(db,p,c,write:!c.isOwner && method != "project_archive"); var r = try record(db,pid,type:"project"); try requireAgentEditAuthority(db,project:r,caller:c); try revision(p,r); let previous = r
        // The workspace root decides which files agents may change, so agents cannot move it.
        if p["root_path"] != nil,!c.isOwner { throw CoreError("HUMAN_CHANNEL_REQUIRED","Only the owner can move the project's workspace root, because it sets which files agents may change.") }
        try validateProjectSettingsPatch(p,project:&r)
        if let new = p["root_path"] as? String {
            let path = canonical(new); var dir: ObjCBool = false; guard FileManager.default.fileExists(atPath:path,isDirectory:&dir),dir.boolValue else { throw CoreError("FILE_ACCESS_REQUIRED","Choose an existing directory.") }
            for project in try records(db,type:"project") where project["id"] as? String != pid { if let old = project["root_path"] as? String,!old.isEmpty,(containsPath(old,path)||containsPath(path,old)) { throw CoreError("ROOT_OVERLAP","The writable project root overlaps another project.") } }
            r["root_path"] = path
        }
        if method == "project_archive" { r["archived"] = bool(p,"archived",default:true); if bool(r,"archived") && !bool(previous,"archived") { try requireNoActiveProjectWork(db,project:pid) } }
        var eventData: JSON = ["origin":c.isOwner ? "human_ui" : "agent"]
        if method == "project_archive" {
            let reason = try text(p,"reason",max:4000,required:false)
            if !reason.trimmingCharacters(in:.whitespacesAndNewlines).isEmpty { eventData["reason"] = reason }
        }
        r = try prepareProjectContextChange(db,old:previous,updated:r,caller:c); r = revised(r); try save(db,r,type:"project"); try propagateProjectContextChange(db,old:previous,updated:r,caller:c); try event(db,caller:c,project:pid,entity:pid,kind:"project_updated",data:eventData); return r
    }
    func taxonomyWrite(_ db: Database,_ p: JSON,_ c: Caller,_ method: String) throws -> JSON {
        let pid = try scope(db,p,c,write:true); try requireAgentEditAuthority(db,project:try record(db,pid,type:"project"),caller:c); let type = method.hasPrefix("status") ? "status" : "tag"; var r: JSON
        if method.hasSuffix("create") { r = ["id":uuid(),"project_id":pid,"revision":1,"retired":false,"sort_order":int(p,"sort_order")] }
        else { r = try scoped(db,try text(p,type+"_id"),pid,type:type); try revision(p,r); r = revised(r) }
        if method.hasSuffix("retire") {
            if type == "status",let replacementID = p["remap_target_status_id"] as? String {
                let target = try scoped(db,replacementID,pid,type:"status")
                guard target["id"] as? String != r["id"] as? String,!bool(target,"retired"),target["category"] as? String == r["category"] as? String else { throw CoreError("INVALID_TRANSITION","Retirement requires a current replacement with the same behavior.") }
                let affected = try records(db,type:"task",project:pid).filter {$0["status_id"] as? String == r["id"] as? String}
                let revisions = p["expected_task_revisions"] as? JSON ?? [:]
                guard Set(revisions.keys) == Set(affected.compactMap {$0["id"] as? String}) else { throw CoreError("REVISION_CONFLICT","Preview every affected ticket revision before retiring and remapping a status.") }
                for var task in affected {
                    try revision(["expected_revision":revisions[(try StoredRecord(task, family: "task").string("id"))] ?? NSNull()],task)
                    guard task["active_attempt_id"] == nil,task["active_verification_request_id"] == nil else { throw CoreError("CLAIM_CONFLICT","A status retirement cannot move active work.") }
                    task["status_id"] = target["id"]; task = revised(task); try save(db,task,type:"task")
                    try recordTicketStatusAction(db,task:task,caller:c)
                    try event(db,caller:c,project:pid,entity:task["id"] as? String,kind:"status_remapped",data:["from_status_id":r["id"]!,"to_status_id":target["id"]!])
                }
            }
            if type == "status",["queued","active","review","blocked","done"].contains(r["category"] as? String ?? ""),try records(db,type:"status",project:pid).filter({$0["category"] as? String == r["category"] as? String && !bool($0,"retired")}).count <= 1 { throw CoreError("STATUS_REQUIRED","Keep at least one status for this protected behavior.") }
            if type == "status",try records(db,type:"task",project:pid).contains(where: {$0["status_id"] as? String == r["id"] as? String}) { throw CoreError("STATUS_IN_USE","Move the affected tasks before retiring this status.") }
            r["retired"] = true
        } else {
            if p["name"] != nil || method.hasSuffix("create") { r["name"] = try text(p,"name",max:100) }; if let color = p["color"] { r["color"] = color }; if r["color"] == nil { r["color"] = "gray" }; if let order = p["sort_order"] { r["sort_order"] = order }
            if type == "status" { let category = p["category"] as? String ?? r["category"] as? String ?? "parked"; guard TicketStatusCategory.wireValues.contains(category) else { throw CoreError("INVALID_INPUT","Choose a supported status behavior.") }; if r["category"] != nil && r["category"] as? String != category { throw CoreError("POLICY_DENIED","Create a new behavior and move tasks explicitly.") }; r["category"] = category }
        }
        try save(db,r,type:type)
        var project = try record(db,pid,type:"project");project["taxonomy_revision"] = int(project,"taxonomy_revision",default:1)+1;project = revised(project);try save(db,project,type:"project")
        let snapshot: JSON = ["id":uuid(),"project_id":pid,"taxonomy_revision":project["taxonomy_revision"]!,"statuses":try records(db,type:"status",project:pid),"tags":try records(db,type:"tag",project:pid),"revision":1,"created_at":now()];try save(db,snapshot,type:"taxonomy_revision")
        try event(db,caller:c,project:pid,entity:r["id"] as? String,kind:type+"_updated",data:["origin":c.isOwner ? "human_ui" : "agent"]); return r
    }
    func validateAssignment(_ a: Any) throws {
        if let s = a as? String { guard ["human","unassigned"].contains(s) else { throw CoreError("INVALID_INPUT","Choose human or an eligible worker connection.") }; return }
        guard let a = a as? JSON,let kind = a["kind"] as? String,["human","agent","unassigned"].contains(kind),a["access_mode"] as? String != "observer_messenger" else { throw CoreError("FORBIDDEN","Assistant profiles cannot be work assignees.") }
    }
    func taskEdit(_ db: Database,_ p: JSON,_ c: Caller) throws -> JSON {
        try worker(c); let pid = try scope(db,p,c,write:true); var r = try task(db,p,pid); try revision(p,r)
        let patch = p["patch"] as? JSON ?? p
        let previousAssignment = r["planned_assignee"] ?? NSNull()
        if let assignment = patch["planned_assignee"] {
            try validateAssignment(assignment)
            try requireRetirementSafe(db,task:r)
            let previousKind = previousAssignment as? String ?? (previousAssignment as? JSON)?["kind"] as? String ?? "unassigned"
            let nextKind = assignment as? String ?? (assignment as? JSON)?["kind"] as? String ?? "unassigned"
            let sameAssignment = try previousKind == nextKind && (previousKind != "agent" || jsonString(previousAssignment) == jsonString(assignment))
            let requiresReason = previousKind != "unassigned" && !sameAssignment
            if requiresReason,patch["assignment_reason"] == nil {
                throw CoreError("INVALID_INPUT","assignment_reason is required to change an existing planned assignee.")
            }
            if !sameAssignment { r.removeValue(forKey:"assignment_reason") }
            if requiresReason || patch["assignment_reason"] != nil {
                r["assignment_reason"] = try text(patch,"assignment_reason",max:4000)
            }
        }
        let choices = ["kind":TicketKind.wireValues,"readiness":["draft","ready"],"priority":["urgent","high","normal","low","none"]]
        for (field,allowed) in choices where patch[field] != nil {
            guard let value = patch[field] as? String,allowed.contains(value) else { throw CoreError("INVALID_INPUT","Unsupported ticket \(field).") }
        }
        if let kind = patch["kind"] as? String,kind != r["kind"] as? String,r["active_attempt_id"] != nil || r["active_verification_request_id"] != nil {
            throw CoreError("CLAIM_CONFLICT","Release the active work before changing the ticket kind.")
        }
        var removedStarterFields: JSON = [:]
        if let kind = patch["kind"] as? String,kind != r["kind"] as? String,patch["starter_fields"] == nil { removedStarterFields = starterFieldsForKindChange(&r,newKind:kind) }
        if patch["starter_fields"] != nil {
            if let fields = try validatedStarterFields(patch["starter_fields"],kind:patch["kind"] as? String ?? r["kind"] as? String ?? "work") { r["starter_fields"] = fields } else { r.removeValue(forKey:"starter_fields") }
        }
        for key in ["title","brief","kind","priority","order","planned_assignee","assignment_reason","epic_id","tag_ids","acceptance","readiness"] {
            guard let value = patch[key] else { continue }
            if key == "planned_assignee" { try validateAssignment(value); if let a = value as? JSON,let sid = a["session_id"] as? String { let s = try scoped(db,sid,pid,type:"session"); guard s["role"] as? String != "assistant" else { throw CoreError("FORBIDDEN","An assistant cannot be assigned work.") } } }
            if key == "title" { _ = try text(patch,key,max:2000) }
            if key == "brief" { _ = try text(patch,key,required:false) }
            if key == "tag_ids" { for id in strings(patch,key) { _ = try scoped(db,id,pid,type:"tag") } }
            if key == "epic_id" { try editTaskEpic(db,task:&r,value:value);continue }
            if ["acceptance","brief"].contains(key) { r["acceptance_revision"] = int(r,"acceptance_revision",default:1)+1; r.removeValue(forKey:"current_manifest_id") }
            r[key] = value
        }
        if r["readiness"] as? String == "ready" { guard !(r["brief"] as? String ?? "").trimmingCharacters(in:.whitespacesAndNewlines).isEmpty else { throw CoreError("NOT_READY","Add the intended outcome before making this task Ready.") } }
        _ = try requiredEpicID(r["epic_id"])
        let project = try record(db,pid,type:"project")
        try validateTaskPolicyAssignment(db,project:project,task:&r,input:patch,caller:c)
        if patch["readiness"] as? String == "ready" { try requireNotSuperseded(r) }
        var editData: JSON = [:]
        if patch["planned_assignee"] != nil {
            editData = ["from_assignee":previousAssignment,"to_assignee":r["planned_assignee"]!,"origin":c.isOwner ? "human_ui" : "agent"]
            editData["assignment_reason"] = r["assignment_reason"]
        }
        if !removedStarterFields.isEmpty { editData["removed_starter_fields"] = removedStarterFields }
        r = revised(r); try save(db,r,type:"task"); try event(db,caller:c,project:pid,entity:r["id"] as? String,kind:"task_edited",data:editData); return try taskProjection(db,r)
    }
    func status(_ db: Database,_ pid: String,_ category: String) throws -> JSON { guard let s = try records(db,type:"status",project:pid).first(where: {$0["category"] as? String == category && !bool($0,"retired")}) else { throw CoreError("INVALID_TRANSITION","This project has no available \(category) status.") }; return s }
    func taskTransition(_ db: Database,_ p: JSON,_ c: Caller,operation: TicketStatusOperation = .individual) throws -> JSON {
        try worker(c); let pid = try scope(db,p,c,write:true); var r = try task(db,p,pid); try revision(p,r)
        let target: JSON
        if let sid = p["target_status_id"] as? String ?? p["status_id"] as? String { target = try scoped(db,sid,pid,type:"status") }
        else { let action = p["action"] as? String ?? "queue"; let map = ["queue":"queued","reopen":"queued","defer":"parked","block":"blocked","cancel":"canceled"]; guard let category = map[action] else { throw CoreError("INVALID_TRANSITION","Use claim, submit and completion handlers for protected work states.") }; target = try status(db,pid,category) }
        guard !bool(target,"retired"),!["active","review","done"].contains(target["category"] as? String ?? "") else { throw CoreError("INVALID_TRANSITION","This status requires a real work claim, review submission or completion gate.") }
        try requireRetirementSafe(db,task:r)
        let previous = try scoped(db,(try StoredRecord(r, family: "task").string("status_id")),pid,type:"status")
        let isReopen = p["action"] as? String == "reopen" || (["done","canceled"].contains(previous["category"] as? String ?? "") && target["category"] as? String != previous["category"] as? String)
        let reason = (isReopen || target["category"] as? String == "canceled") ? try text(p,"reason",max:4000) : try text(p,"reason",max:4000,required:false)
        if isReopen && target["category"] as? String != "queued" { throw CoreError("INVALID_TRANSITION","Reopen a finished or canceled ticket to Queued with a reason.") }
        if isReopen {
            try reopenRelationDisposition(db,task:&r,caller:c)
            r.removeValue(forKey:"current_manifest_id");r.removeValue(forKey:"completed_at");r.removeValue(forKey:"release_hold")
            r["reopened_at"] = now()
        }
        if target["category"] as? String == "queued" { try requireQueueEligibility(db,task:r) }
        r["status_id"] = target["id"]
        r = revised(r)
        try save(db,r,type:"task")
        try recordTicketStatusAction(db,task:r,caller:c,operation:operation)
        let transitionData: JSON = [
            "status":try StoredRecord(target, family: "status").requiredValue("name"),
            "from_status_id":try StoredRecord(previous, family: "status").requiredValue("id"),
            "to_status_id":try StoredRecord(target, family: "status").requiredValue("id"), "reason":reason
        ]
        try event(db,caller:c,project:pid,entity:r["id"] as? String,kind:"task_transitioned",data:transitionData)
        return try taskProjection(db,r)
    }
    func taskArchive(_ db: Database,_ p: JSON,_ c: Caller) throws -> JSON {
        let pid = try scope(db,p,c,write:true); try requireAgentEditAuthority(db,project:try record(db,pid,type:"project"),caller:c); var r = try task(db,p,pid); try revision(p,r); try requireRetirementSafe(db,task:r)
        let action = p["action"] as? String ?? "archive"
        guard ["archive","unarchive","trash","restore"].contains(action) else { throw CoreError("INVALID_INPUT","Unsupported archive action.") }
        let reason = try text(p,"reason",max:4000,required:false)
        var eventData: JSON = ["origin":c.isOwner ? "human_ui" : "agent"]
        if !reason.trimmingCharacters(in:.whitespacesAndNewlines).isEmpty { eventData["reason"] = reason }
        if action == "archive" { if bool(p,"cleanup") { try queueArchiveRetentionCleanup(db,task:r,previewID:p["cleanup_preview_id"] as? String,caller:c) }; r["archived"] = true; r["archived_at"] = now() }
        if action == "unarchive" {try cancelArchiveCleanupForUnarchive(db,task:r,caller:c); r["archived"] = false }
        if action == "trash" { r["trashed"] = true; r["trash_reason"] = reason; r["trashed_at"] = now() }
        if action == "restore" { r["trashed"] = false }
        if bool(p,"undo"),action == "unarchive" { try requireArchiveUndoSafe(db,task:r) }
        r = revised(r); try save(db,r,type:"task"); try event(db,caller:c,project:pid,entity:r["id"] as? String,kind:"task_"+action,data:eventData)
        var result = try taskProjection(db,r)
        if ["archive","unarchive"].contains(action) {
            result["cleaned_original_count"] = try Int.fetchOne(db,sql:"SELECT COUNT(*) FROM records WHERE type='attachment' AND project_id=? AND json_extract(data,'$.task_id')=? AND " +
                "json_extract(data,'$.availability')='original_cleaned'",arguments:[pid,(try StoredRecord(r, family: "task").string("id"))]) ?? 0
        }
        return result
    }
}
