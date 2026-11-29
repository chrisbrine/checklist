import Foundation
import GRDB

/// One store-wide designation, separate from project enrollment and policy.
private struct OrchestratorDesignation: Codable {
    struct Registration: Codable {
        let sessionID: String
        let projectID: String
        let installation: String
        let generation: String
    }

    struct OwnerAnswer: Codable {
        let requestID: String
        let responseID: String
        let text: String
        let answeredAt: String

        var projection: JSON {
            ["source":"owner_answer","request_id":requestID,"response_id":responseID,
             "answer_text":text,"answered_at":answeredAt]
        }
    }

    let revision: Int
    let grantID: String
    let incarnation: String
    let registration: Registration?
    let ownerAnswer: OwnerAnswer?
    let confirmationSequence: Int64?
    let lastRevocationSequence: Int64?

    static let key = "checklist-orchestrator-designation"
}

extension CommandRouter {
    private func orchestratorDesignation(_ db: Database) throws -> OrchestratorDesignation? {
        guard let value = try storeString(db,sql:"SELECT value FROM metadata WHERE key=?",arguments:[OrchestratorDesignation.key]) else {return nil}
        let designation = try JSONDecoder().decode(OrchestratorDesignation.self,from:Data(value.utf8))
        return designation.incarnation == incarnation ? designation : nil
    }

    private func currentOrchestratorSession(_ db: Database, designation: OrchestratorDesignation) throws -> JSON? {
        guard let registration = designation.registration else {return nil}
        let session: JSON
        do {session = try record(db,registration.sessionID,type:"session")}
        catch let error as CoreError where error.code == "NOT_FOUND" {return nil}
        guard isDesignatableSession(session),
              EnvelopeStorageIdentity.equal(session["project_id"] as? String,registration.projectID),
              EnvelopeStorageIdentity.equal(session["installation"] as? String,registration.installation),
              EnvelopeStorageIdentity.equal(session["authorization_generation"] as? String,registration.generation),
              try orchestratorBindingRoot(db,session) != nil else {return nil}
        return session
    }

    private func orchestratorBindingRoot(_ db: Database, _ session: JSON) throws -> String? {
        guard let projectID = session["project_id"] as? String,
              let workspace = session["workspace"] as? String,!workspace.isEmpty else {return nil}
        let project: JSON
        do {project = try record(db,projectID,type:"project")}
        catch let error as CoreError where error.code == "NOT_FOUND" {return nil}
        guard let root = project["root_path"] as? String,!root.isEmpty,
              containsPath(root,workspace) else {return nil}
        return root
    }

    private func isDesignatableSession(_ session: JSON) -> Bool {
        session["role"] as? String == "worker" && session["state"] as? String == "connected" &&
            !bool(session,"restore_quarantined") && !bool(session,"owner_revoked") &&
            (session["execution_domain"] as? String)?.isEmpty == false &&
            providerPlugins.plugin(session["provider"] as? String ?? "",requiring:.workSession) != nil
    }

    func orchestratorSettings(_ db: Database, _ caller: Caller) throws -> JSON {
        try owner(caller)
        guard let designation = try orchestratorDesignation(db) else {
            return ["revision":0,"designation":NSNull()]
        }
        guard let registration = designation.registration else {
            return ["revision":designation.revision,"designation":NSNull()]
        }
        let current = try currentOrchestratorSession(db,designation:designation)
        var projection: JSON = ["session_id":registration.sessionID,"project_id":registration.projectID,
                                "label":current?["label"] ?? registration.sessionID,"active":current != nil]
        projection["owner_confirmation"] = designation.ownerAnswer?.projection
        return ["revision":designation.revision,"designation":projection]
    }

    func setOrchestrator(_ db: Database, _ params: JSON, _ caller: Caller) throws -> JSON {
        try owner(caller)
        let prior = try orchestratorDesignation(db)
        if let expected = params["expected_revision"] {
            _ = try ArchiveCleanupJob.integer(expected)
        }
        try revision(params,["revision":prior?.revision ?? 0])
        let registration: OrchestratorDesignation.Registration?
        switch try text(params,"action",max:20) {
        case "designate":
            guard Set(params.keys).isSubset(of:["command_id","expected_revision","action","session_id"]) else {
                throw CoreError("INVALID_INPUT","Choose the exact session to designate.")
            }
            let id = try text(params,"session_id",max:100)
            let session = try record(db,id,type:"session")
            guard isDesignatableSession(session),
                  let project = session["project_id"] as? String,
                  let installation = session["installation"] as? String,
                  let generation = session["authorization_generation"] as? String,
                  try orchestratorBindingRoot(db,session) != nil else {
                throw CoreError("UNVERIFIED_SESSION","Choose a connected native worker with a registered workspace.")
            }
            if prior?.registration?.sessionID == id,
               prior?.registration?.installation == installation,
               prior?.registration?.generation == generation {return try orchestratorSettings(db,caller)}
            registration = .init(sessionID:id,projectID:project,installation:installation,generation:generation)
        case "revoke":
            guard Set(params.keys).isSubset(of:["command_id","expected_revision","action"]) else {
                throw CoreError("INVALID_INPUT","Revoke the current designation.")
            }
            guard prior?.registration != nil else {return try orchestratorSettings(db,caller)}
            registration = nil
        default: throw CoreError("INVALID_INPUT","Choose designate or revoke.")
        }
        let revision = (prior?.revision ?? 0) + 1
        let subject = registration ?? prior?.registration
        try event(db,caller:caller,project:subject?.projectID,entity:subject?.sessionID,
                  kind:registration == nil ? "checklist_orchestrator_revoked" : "checklist_orchestrator_designated",
                  data:["origin":"human_ui","prior_session_id":prior?.registration?.sessionID as Any? ?? NSNull(),
                        "session_id":subject?.sessionID as Any? ?? NSNull(),"designation_revision":revision])
        let eventSequence = db.lastInsertedRowID
        try saveOrchestrator(db,.init(revision:revision,grantID:uuid(),incarnation:incarnation,registration:registration,
            ownerAnswer:nil,confirmationSequence:registration == nil ? nil : eventSequence,
            lastRevocationSequence:registration == nil ? eventSequence : prior?.lastRevocationSequence))
        return try orchestratorSettings(db,caller)
    }

    private func saveOrchestrator(_ db: Database, _ designation: OrchestratorDesignation) throws {
        let value = String(decoding:try JSONEncoder().encode(designation),as:UTF8.self)
        try db.execute(sql:"INSERT INTO metadata(key,value) VALUES (?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                       arguments:[OrchestratorDesignation.key,value])
    }

    func applyOrchestratorAnswer(_ db: Database, _ params: JSON, _ caller: Caller) throws -> JSON {
        guard caller.role == "worker",let sid = caller.sessionID,let domain = caller.executionDomain else {
            throw CoreError("FORBIDDEN","Only the enrolled worker who created the request can apply the owner's answer.")
        }
        let pid = try scope(db,params,caller)
        let requestID = try text(params,"request_id",max:100),responseID = try text(params,"response_id",max:100)
        let request: JSON
        do {request = try scoped(db,requestID,pid,type:"request")}
        catch let error as CoreError where error.code == "NOT_FOUND" {
            throw orchestratorAnswerRefusal("request_not_in_project","This request is not in this project. Check project_id and request_id.")
        }
        guard EnvelopeStorageIdentity.equal(request["requester_session_id"] as? String,sid) else {
            throw orchestratorAnswerRefusal("request_not_created_by_caller","Use the worker conversation that created this request.")
        }
        let session = try record(db,sid,type:"session")
        guard isDesignatableSession(session),let home = session["project_id"] as? String,
              let installation = session["installation"] as? String,let generation = session["authorization_generation"] as? String,
              EnvelopeStorageIdentity.equal(installation,caller.installation),
              EnvelopeStorageIdentity.equal(session["execution_domain"] as? String,domain),
              try orchestratorBindingRoot(db,session) != nil else {
            throw orchestratorAnswerRefusal("session_not_registered","Reconnect the original worker conversation before applying its answer.")
        }
        _ = try scope(db,["project_id":home],caller)
        let answer = try orchestratorOwnerAnswer(db,request:request,project:pid,requestID:requestID,responseID:responseID,
                                                sessionID:sid,installation:installation)
        let prior = try orchestratorDesignation(db)
        if let prior {
            let revokedAfterAnswer = try prior.lastRevocationSequence.map { $0 > answer.sequence } ??
                (prior.revision > 0 && Int.fetchOne(db,sql:"SELECT 1 FROM events WHERE seq>? AND kind='checklist_orchestrator_revoked' LIMIT 1",
                                                    arguments:[answer.sequence]) != nil)
            if revokedAfterAnswer {
                throw orchestratorAnswerRefusal("revoked_after_answer","The owner revoked access after this answer. Use a newer owner answer.")
            }
            if let registered = prior.registration,prior.ownerAnswer?.responseID != responseID {
                let confirmation = try prior.confirmationSequence ?? Int64.fetchOne(db,sql:"""
                    SELECT seq FROM events WHERE project_id=? AND entity_id=? AND kind='checklist_orchestrator_designated'
                    ORDER BY seq DESC LIMIT 1
                    """,arguments:[registered.projectID,registered.sessionID])
                if let confirmation,confirmation > answer.sequence {
                    throw orchestratorAnswerRefusal("newer_designation_exists","The owner confirmed a later designation. Use that answer or ask for a new one.")
                }
            }
        }
        let alreadyApplied = prior?.ownerAnswer?.responseID == responseID && prior?.registration?.generation == generation
            && prior?.registration?.installation == installation && prior?.registration?.sessionID == sid
        let result: JSON = ["status":"designated_from_answer","request_id":requestID,"response_id":responseID,
                            "session_id":sid,"already_applied":alreadyApplied]
        if alreadyApplied {return result}
        let latestRevocation = prior?.lastRevocationSequence
        let registration = OrchestratorDesignation.Registration(sessionID:sid,projectID:home,installation:installation,generation:generation)
        let next = OrchestratorDesignation(revision:(prior?.revision ?? 0) + 1,grantID:uuid(),incarnation:incarnation,
            registration:registration,ownerAnswer:answer.confirmation,confirmationSequence:answer.sequence,
            lastRevocationSequence:latestRevocation)
        try saveOrchestrator(db,next)
        try event(db,caller:caller,project:pid,entity:request["task_id"] as? String,
                  kind:"checklist_orchestrator_answer_applied",data:result.merging([
                    "origin":"agent","owner_confirmation":answer.confirmation.projection,"designation_revision":next.revision
                  ]) {_,new in new})
        return result
    }

    private func orchestratorAnswerRefusal(_ reason: String,_ message: String) -> CoreError {
        CoreError("ORCHESTRATOR_DESIGNATION_ANSWER_REFUSED",message,details:["reason":reason])
    }

    private func orchestratorOwnerAnswer(_ db: Database, request: JSON, project: String, requestID: String,
                                         responseID: String, sessionID: String, installation: String) throws
        -> (confirmation: OrchestratorDesignation.OwnerAnswer, sequence: Int64) {
        let responses = request["responses"] as? [JSON] ?? []
        guard let response = responses.first(where:{EnvelopeStorageIdentity.equal($0["id"] as? String,responseID)}) else {
            throw orchestratorAnswerRefusal("response_not_on_request","This response does not belong to the request. Check response_id.")
        }
        guard response["origin"] as? String == "human_ui",response["source_session_id"] as? String == "human" else {
            throw orchestratorAnswerRefusal("response_not_from_owner","Use the owner's answer sent from the Checklist app.")
        }
        guard bool(response,"complete"),["answered","send"].contains(response["action"] as? String ?? "") else {
            throw orchestratorAnswerRefusal("answer_not_complete","Wait for a complete owner answer on this request.")
        }
        guard int(response,"form_revision",default:1) == int(request,"form_revision",default:1),
              response["form_identity"] as? String == nil || response["form_identity"] as? String == request["form_identity"] as? String else {
            throw orchestratorAnswerRefusal("answer_for_old_form","This response answers an older form. Use the answer to the current form.")
        }
        guard request["state"] as? String == "answered" else {
            throw orchestratorAnswerRefusal("answer_not_complete","This request no longer has a complete current answer.")
        }
        guard EnvelopeStorageIdentity.equal(responses.last(where:{bool($0,"complete")})?["id"] as? String,responseID) else {
            throw orchestratorAnswerRefusal("answer_superseded","The owner gave a later complete answer. Use that response.")
        }
        guard let stated = Self.orchestratorGrantText(request:request,response:response) else {
            throw orchestratorAnswerRefusal("no_grant_in_answer","The owner's answer must explicitly grant access to all projects or every project.")
        }
        guard let answeredAt = response["created_at"] as? String,let answered = StoredClock.shared.date(from:answeredAt) else {
            throw orchestratorAnswerRefusal("answer_time_unknown","This response has no readable answer time. Use a new owner answer.")
        }
        let foreign = orchestratorAnswerRefusal("answer_from_other_installation","This answer belongs to a different installation or came before this store was restored. Use a new owner answer.")
        let suffix = ":" + sessionID
        guard let requester = request["requester"] as? String,requester.utf8.suffix(suffix.utf8.count).elementsEqual(suffix.utf8),
              let original = String(bytes:requester.utf8.dropLast(suffix.utf8.count),encoding:.utf8),
              EnvelopeStorageIdentity.equal(Self.nativeInstallation(original),Self.nativeInstallation(installation)) else {throw foreign}
        // The indexed ticket history proves the genuine answer, including for
        // answers recorded before the store binding fields were introduced.
        guard let taskID = request["task_id"] as? String,
              let evidence = try storeRow(db,sql:"""
                SELECT seq,data FROM events WHERE project_id=? COLLATE BINARY AND entity_id=? COLLATE BINARY
                  AND kind='human_request_answered' AND json_extract(data,'$.request_id')=? COLLATE BINARY
                  AND json_extract(data,'$.response_id')=? COLLATE BINARY AND json_extract(data,'$.complete')=1
                  AND json_extract(data,'$.form_revision')=? AND substr(actor,-6)=':owner'
                ORDER BY seq DESC LIMIT 1
                """,arguments:[project,taskID,requestID,responseID,int(response,"form_revision",default:1)]) else {throw foreign}
        let provenance = jsonObject(evidence["data"] as String)
        if provenance["answer_store_incarnation"] != nil || provenance["answer_store_binding"] != nil {
            guard provenance["answer_store_incarnation"] as? String == incarnation,
                  provenance["answer_store_binding"] as? String == hash(Data(root.path.utf8)) else {throw foreign}
        } else {
            // Slot startup can open a backup with the same store incarnation.
            // Only new, root-bound owner answers establish authority there.
            guard allowsLegacyOrchestratorAnswers else {throw foreign}
            if let raw = try storeString(db,sql:"SELECT value FROM metadata WHERE key='restore_receipt'") {
                guard let restored = jsonObject(raw)["restored_at"] as? String,
                      let restoredAt = StoredClock.shared.date(from:restored),answered > restoredAt else {throw foreign}
            }
        }
        return (.init(requestID:requestID,responseID:responseID,text:stated,answeredAt:answeredAt),evidence["seq"] as Int64)
    }

    /// Native credentials rotate the trailing UUID, while the installation and
    /// authenticated thread stay the same. Older registrations use a bare ID.
    private static func nativeInstallation(_ value: String) -> String {
        guard let separator = value.lastIndex(of:"/"),UUID(uuidString:String(value[value.index(after:separator)...])) != nil else {return value}
        return String(value[..<separator])
    }

    private static let orchestratorGrantPattern = #"\A(?:yes[, ]+)?(?:(?:(?:the )?checklist orchestrator|(?:the )?orchestrator|you|this session) (?:should have|may have|can have|has|can use|may use) |(?:grant |give |allow )?(?:(?:the )?checklist orchestrator |(?:the )?orchestrator |this session )?)?(?:(?:full )?access (?:to |across ))?(?:everything in )?(?:all projects|every project)[.!]?\z"#
    private static let orchestratorScopeFragment = #"\A(?:yes[, ]+)?(?:everything in )?(?:all projects|every project)[.!]?\z"#
    private static let restrictiveQuestion = #"\b(?:no|not|never|cannot|deny|denied|restrict\w*|revoke\w*|without|exclude\w*|except|block\w*|limit\w*|(?:don|doesn|shouldn|can|mustn)['’]t)\b"#

    private static func orchestratorGrantText(request: JSON,response: JSON) -> String? {
        let questions = request["questions"] as? [JSON] ?? []
        var grants: [String] = []
        for answer in response["answers"] as? [JSON] ?? [] {
            guard let question = questions.first(where:{EnvelopeStorageIdentity.equal($0["id"] as? String,answer["question_id"] as? String)}) else {continue}
            let options = question["options"] as? [JSON] ?? []
            var values = strings(answer,"option_ids").compactMap { id in
                options.first(where:{EnvelopeStorageIdentity.equal($0["id"] as? String,id)})?["label"] as? String
            }
            for field in ["custom_text","text"] {if let value = answer[field] as? String {values.append(value)}}
            let normalized = values.map {$0.split(whereSeparator:\.isWhitespace).joined(separator:" ").lowercased()}
            for (value,words) in zip(values,normalized) {
                if words.range(of:orchestratorGrantPattern,options:.regularExpression) != nil {
                    if normalized.contains(where:{["no","not now","keep"].contains($0)}) {return nil}
                    if words.range(of:orchestratorScopeFragment,options:.regularExpression) != nil,
                       (question["prompt"] as? String ?? "").lowercased().range(of:restrictiveQuestion,options:.regularExpression) != nil {return nil}
                    grants.append(value)
                } else if words.contains("all projects") || words.contains("every project") {return nil}
            }
        }
        return grants.count == 1 ? grants[0] : nil
    }

    /// Resolve against the transaction doing the read or write. Transport
    /// authentication and the original workspace grant are still required.
    func orchestratorGrant(_ db: Database, _ caller: Caller) throws -> String? {
        guard caller.role == "worker",let sid = caller.sessionID,
              let domain = caller.executionDomain,!domain.isEmpty,
              let workspace = caller.workspace,
              let designation = try orchestratorDesignation(db),
              let registration = designation.registration,
              EnvelopeStorageIdentity.equal(sid,registration.sessionID),
              EnvelopeStorageIdentity.equal(caller.installation,registration.installation),
              caller.projectIDs.contains(where:{EnvelopeStorageIdentity.equal($0,registration.projectID)}),
              let session = try currentOrchestratorSession(db,designation:designation),
              EnvelopeStorageIdentity.equal(session["execution_domain"] as? String,domain),
              let root = try record(db,registration.projectID,type:"project")["root_path"] as? String,
              !root.isEmpty,containsPath(canonical(root),canonical(workspace)) else {return nil}
        return designation.grantID
    }

    /// The project view uses a distinct generation so revocation followed by
    /// designation never reactivates cross-project claims or deliveries.
    func orchestratorSession(_ db: Database, _ project: String, id: String? = nil) throws -> JSON? {
        guard let designation = try orchestratorDesignation(db),let registration = designation.registration,
              id == nil || EnvelopeStorageIdentity.equal(id,registration.sessionID),
              let session = try currentOrchestratorSession(db,designation:designation),
              !EnvelopeStorageIdentity.equal(session["project_id"] as? String,project),
              !strings(session,"project_ids").contains(where:{EnvelopeStorageIdentity.equal($0,project)}) else {return nil}
        var scoped = session
        scoped["_orchestrator_project_view"] = true
        scoped["project_ids"] = [project]
        scoped["authorization_generation"] = designation.grantID
        return scoped
    }

    func effectiveProjectIDs(_ db: Database, _ caller: Caller) throws -> [String] {
        guard try orchestratorGrant(db,caller) != nil else {return caller.projectIDs}
        return try records(db,type:"project").compactMap {$0["id"] as? String}.sorted()
    }
}
