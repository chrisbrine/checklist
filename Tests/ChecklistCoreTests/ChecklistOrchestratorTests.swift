import Foundation
import GRDB
import XCTest
@testable import ChecklistCore

extension CoreTests {
    private func orchestratorProject(_ name: String) throws -> JSON {
        let root = directory.appendingPathComponent(name)
        try FileManager.default.createDirectory(at:root,withIntermediateDirectories:true)
        return try call("project_create",["name":name,"root_path":root.path])
    }

    private func orchestratorWorker(_ project: JSON, label: String, installation suppliedInstallation: String? = nil) throws -> Caller {
        let id = try XCTUnwrap(project["id"] as? String)
        let root = try XCTUnwrap(project["root_path"] as? String)
        let sessionID = UUID().uuidString.lowercased()
        let installation = suppliedInstallation ?? ("fixture-" + label)
        let domain = "codex:orchestrator-fixture:" + label
        _ = try call("session_register",["project_id":id,"session_id":sessionID,"installation":installation,
            "provider":"codex","workspace":root,"execution_domain":domain,"label":label])
        return Caller(role:"worker",installation:installation,projectIDs:[id],sessionID:sessionID,
                      workspace:root,executionDomain:domain)
    }

    private func designateOrchestrator(_ worker: Caller, revision: Int = 0) throws -> JSON {
        try call("checklist_orchestrator_set",["action":"designate","session_id":try XCTUnwrap(worker.sessionID),
                                             "expected_revision":revision])
    }

    func testCL532DesignatedWorkerReadsAndWritesAcrossProjectsIncludingArchived() throws {
        let home = try orchestratorProject("Checklist")
        let target = try orchestratorProject("Another game")
        let archive = try orchestratorProject("Archived game")
        let worker = try orchestratorWorker(home,label:"orchestrator")
        let targetID = try XCTUnwrap(target["id"] as? String), archiveID = try XCTUnwrap(archive["id"] as? String)
        let ticket = try task(target), archivedTicket = try task(archive)
        let source = directory.appendingPathComponent("attachment.txt")
        try Data("Archived original fixture".utf8).write(to:source)
        let attachment = try call("attachment_add",["project_id":archiveID,"task_id":archivedTicket["id"]!,"path":source.path])
        let original = URL(fileURLWithPath:try XCTUnwrap(attachment["path"] as? String))
        try FileManager.default.moveItem(at:original,to:directory.appendingPathComponent("retained-original.txt"))
        _ = try call("project_archive",["project_id":archiveID,"expected_revision":archive["revision"]!,"archived":true])

        assertCode("FORBIDDEN") {_ = try self.call("task_list",["project_id":targetID],worker)}
        assertCode("FORBIDDEN") {_ = try self.call("attachment_missing_list",["project_id":archiveID],worker)}
        let settings = try designateOrchestrator(worker)
        XCTAssertEqual(settings["revision"] as? Int,1)
        XCTAssertTrue(bool(try XCTUnwrap(settings["designation"] as? JSON),"active"))
        let baseGeneration = try router.dbQueue.read { db in
            try router.callerSessionGeneration(db,worker,project:worker.projectIDs[0])
        }
        let info = try router.handleIndependentRead(method:"service_info",params:["project_id":archiveID],
            caller:worker,expectedAuthorizationGeneration:baseGeneration)
        let data = try XCTUnwrap(info["data"] as? JSON)
        XCTAssertEqual(Set(strings(data,"project_ids")),Set([worker.projectIDs[0],targetID,archiveID]))
        XCTAssertTrue(bool(try XCTUnwrap(data["caller"] as? JSON),"checklist_orchestrator"))
        let listed = try XCTUnwrap(try call("project_list",["include_archived":true],worker)["projects"] as? [JSON])
        XCTAssertEqual(Set(listed.compactMap {$0["id"] as? String}),Set(strings(data,"project_ids")))

        let message = try call("message_send",["project_id":targetID,"task_id":ticket["id"]!,"body":"Cross-project note."],worker)
        XCTAssertEqual(message["origin"] as? String,"agent")
        XCTAssertEqual(message["project_id"] as? String,targetID)
        XCTAssertEqual((try call("task_get",["project_id":targetID,"task_id":ticket["id"]!],worker))["id"] as? String,ticket["id"] as? String)
        let found = try call("attachment_missing_list",["project_id":archiveID],worker)
        XCTAssertEqual(found["unsettled_count"] as? Int,1)
        let managed = try call("storage_missing_list",["project_id":archiveID],worker)
        let issue = try XCTUnwrap((managed["files"] as? [JSON])?.first)
        XCTAssertEqual(issue["record_id"] as? String,attachment["id"] as? String)
        let settled = try call("storage_missing_settle",["project_id":archiveID,"family":"attachment_original",
            "record_id":attachment["id"]!,"relative_path":issue["relative_path"]!,"expected_revision":issue["revision"]!],worker)
        XCTAssertEqual(settled["state"] as? String,"settled")
        XCTAssertEqual((try call("attachment_missing_list",["project_id":archiveID],worker))["unsettled_count"] as? Int,0)
        // Ordinary writes use the registration observed by the transport,
        // while a work claim or delivery uses the effective project generation.
        let archivedEpic = try router.handle(method:"epic_create",params:["project_id":archiveID,
            "command_id":UUID().uuidString,"name":"Archived recovery"],caller:worker,
            observeOperationWriterWait:nil,expectedAuthorizationGeneration:baseGeneration)
        XCTAssertEqual((archivedEpic["data"] as? JSON)?["project_id"] as? String,archiveID)

        try router.dbQueue.read { db in
            let event = try XCTUnwrap(Row.fetchOne(db,sql:"SELECT actor,project_id,data FROM events WHERE kind='checklist_orchestrator_designated'"))
            XCTAssertEqual(event["actor"] as String,owner.principal)
            XCTAssertEqual(jsonObject(event["data"])["origin"] as? String,"human_ui")
            XCTAssertEqual(event["project_id"] as String,home["id"] as? String)
            let settlement = try XCTUnwrap(Row.fetchOne(db,sql:"SELECT actor,project_id FROM events WHERE kind='attachment_original_loss_settled'"))
            XCTAssertEqual(settlement["actor"] as String,worker.principal)
            XCTAssertEqual(settlement["project_id"] as String,archiveID)
        }
    }

    func testCL532RevocationFencesForeignClaimsAndDoesNotChangeOtherGrants() throws {
        let home = try orchestratorProject("Home"), target = try orchestratorProject("Target")
        let worker = try orchestratorWorker(home,label:"orchestrator")
        let other = try orchestratorWorker(target,label:"other")
        let targetID = other.projectIDs[0], homeID = worker.projectIDs[0]
        let ticket = try ready(target,task(target))
        _ = try designateOrchestrator(worker)
        let tokenReceipt = try call("work_claim",["project_id":targetID,"task_id":ticket["id"]!,
            "expected_revision":ticket["revision"]!],worker)
        let checkpoint: JSON = ["project_id":targetID,"attempt_id":tokenReceipt["id"]!,
                                "claim_token":tokenReceipt["claim_token"]!,"progress":"Found the issue."]
        _ = try call("work_checkpoint",checkpoint,worker)
        let cursor = try XCTUnwrap(try router.handle(method:"service_info",params:[:],caller:worker)["event_cursor"] as? String)
        let revokeID = UUID().uuidString
        let revoke: JSON = ["action":"revoke","expected_revision":1]
        let revoked = try call("checklist_orchestrator_set",revoke,nil,revokeID)
        XCTAssertTrue(revoked["designation"] is NSNull)
        XCTAssertEqual(try call("checklist_orchestrator_set",revoke,nil,revokeID)["revision"] as? Int,2)
        assertCode("REVISION_CONFLICT") {_ = try self.designateOrchestrator(worker,revision:1)}
        assertCode("FORBIDDEN") {_ = try self.call("work_checkpoint",checkpoint,worker)}
        assertCode("CURSOR_RESET") {
            try router.dbQueue.read {db in
                let scope = try router.authorizationScope(db,worker)
                _ = try router.cursorSequence(db,["cursor":cursor],caller:worker,scope:scope)
            }
        }
        XCTAssertEqual(strings(try call("service_info",[:],worker),"project_ids"),[homeID])
        XCTAssertEqual(strings(try call("service_info",[:],other),"project_ids"),[targetID])
        XCTAssertNoThrow(try call("task_list",["project_id":targetID],other))
        assertCode("FORBIDDEN") {_ = try self.call("task_list",["project_id":homeID],other)}
        _ = try designateOrchestrator(worker,revision:2)
        assertCode("STALE_CLAIM") {_ = try self.call("work_checkpoint",checkpoint,worker)}
        try router.dbQueue.read { db in
            let event = try XCTUnwrap(Row.fetchOne(db,sql:"SELECT actor,data FROM events WHERE kind='checklist_orchestrator_revoked'"))
            XCTAssertEqual(event["actor"] as String,owner.principal)
            XCTAssertEqual(jsonObject(event["data"])["origin"] as? String,"human_ui")
        }
    }

    func testCL532DesignationKeepsOwnerCommandsAndProjectPolicyProtected() throws {
        let home = try orchestratorProject("Home"), target = try orchestratorProject("Policy target")
        let worker = try orchestratorWorker(home,label:"orchestrator")
        let pid = try XCTUnwrap(target["id"] as? String)
        _ = try designateOrchestrator(worker)
        for method in ["checklist_orchestrator_get","checklist_orchestrator_set","snapshot","human_request_answer",
                       "connection_allow","media_item_decide","restore_create","backup_attention_dismiss"] {
            assertCode("FORBIDDEN") {_ = try self.call(method,[:],worker)}
        }
        var policy = try XCTUnwrap(try call("policy_get",["project_id":pid],worker)["policy"] as? JSON)
        policy["agent_rule_changes"] = "owner_only"
        let input: JSON = ["project_id":pid,"expected_revision":target["revision"]!,
                           "policy":policy,"reason":"Keep project changes with the owner."]
        assertCode("HUMAN_CHANNEL_REQUIRED") {_ = try self.call("policy_apply",input,worker)}
        _ = try call("policy_apply",input)
        assertCode("HUMAN_CHANNEL_REQUIRED") {_ = try self.call("status_create",
            ["project_id":pid,"name":"Policy restricted","category":"parked"],worker)}
        XCTAssertEqual((try call("policy_get",["project_id":pid],worker)["policy"] as? JSON)?["agent_rule_changes"] as? String,"owner_only")
    }

    func testCL532GenerationChangeAndWrongConnectionCannotUseDesignation() throws {
        let home = try orchestratorProject("Home"), target = try orchestratorProject("Target")
        let worker = try orchestratorWorker(home,label:"orchestrator")
        let pid = try XCTUnwrap(target["id"] as? String)
        _ = try designateOrchestrator(worker)
        var wrongHost = worker
        wrongHost.executionDomain = "codex:foreign-host"
        assertCode("FORBIDDEN") {_ = try self.call("task_list",["project_id":pid],wrongHost)}
        var wrongInstallation = worker
        wrongInstallation.installation = "foreign-installation"
        assertCode("FORBIDDEN") {_ = try self.call("task_list",["project_id":pid],wrongInstallation)}
        _ = try call("session_register",["project_id":worker.projectIDs[0],"session_id":worker.sessionID!,
                                       "installation":worker.installation])
        let settings = try call("checklist_orchestrator_get")
        XCTAssertFalse(bool(try XCTUnwrap(settings["designation"] as? JSON),"active"))
        assertCode("FORBIDDEN") {_ = try self.call("task_list",["project_id":pid],worker)}
    }
}

extension CoreTests {
    private func orchestratorRequest(_ worker: Caller, ticket: JSON, questions: [JSON] = [
        ["id":"scope","type":"choice","prompt":"Which projects should the orchestrator access?","allow_custom":true,
         "options":[["id":"all","label":"Grant this session access to all projects."],["id":"keep","label":"Keep"]]]
    ], caseNumber: Int? = nil, superseding answer: JSON? = nil) throws -> JSON {
        let suffix = caseNumber.map { " (fixture \($0))" } ?? ""
        let form = questions.map { question in
            question.merging(["prompt":(question["prompt"] as? String ?? "") + suffix]) {_,new in new}
        }
        var input: JSON = ["project_id":worker.projectIDs[0],"task_id":ticket["id"]!,
            "title":"Orchestrator project access" + suffix,"blocking":false,"questions":form]
        if let answer {
            input["supersedes_answer_id"] = answer["id"]
            input["supersede_reason"] = "The fixture needs a new owner decision after the prior designation changed."
        }
        return try call("human_request_create",input,worker)
    }

    private func answerOrchestratorRequest(_ request: JSON, answers: [JSON], response: String = "answered") throws -> JSON {
        let updated = try call("human_request_answer",["project_id":request["project_id"]!,"request_id":request["id"]!,
            "expected_revision":request["revision"]!,"response":response,"answers":answers,"explanation":"Fixture response"])
        let saved = try XCTUnwrap(updated["responses"] as? [JSON])
        return try XCTUnwrap(saved.last)
    }

    private func orchestratorAnswerInput(_ request: JSON,_ answer: JSON) -> JSON {
        ["project_id":request["project_id"]!,"request_id":request["id"]!,"response_id":answer["id"]!]
    }

    private func assertOrchestratorAnswerRefusal(_ reason: String,_ input: JSON,_ caller: Caller,
                                                 file: StaticString = #filePath,line: UInt = #line) {
        XCTAssertThrowsError(try call("orchestrator_designation_apply_answer",input,caller),file:file,line:line) { error in
            XCTAssertEqual((error as? CoreError)?.code,"ORCHESTRATOR_DESIGNATION_ANSWER_REFUSED",file:file,line:line)
            XCTAssertEqual((error as? CoreError)?.details["reason"] as? String,reason,file:file,line:line)
        }
    }

    func testCL532ApplyAnswerAcrossProjectsReconnectReplayAndRevoke() throws {
        let home = try orchestratorProject("Answer home"), target = try orchestratorProject("Answer target")
        let archived = try orchestratorProject("Answer archived")
        let original = try orchestratorWorker(home,label:"applying worker",installation:"fixture-native/" + uuid())
        let other = try orchestratorWorker(target,label:"scoped worker")
        let homeTicket = try task(home), targetTicket = try task(target), archivedTicket = try task(archived)
        let targetID = other.projectIDs[0], archivedID = try XCTUnwrap(archived["id"] as? String)
        _ = try call("project_archive",["project_id":archivedID,"expected_revision":archived["revision"]!,"archived":true])
        let request = try orchestratorRequest(original,ticket:homeTicket)
        let words = "Checklist orchestrator should have access to everything in all projects"
        let answer = try answerOrchestratorRequest(request,answers:[["question_id":"scope","custom_text":words]])
        let input = orchestratorAnswerInput(request,answer), firstCommand = uuid()
        assertCode("FORBIDDEN") {_ = try call("task_get",["project_id":targetID,"task_id":targetTicket["id"]!],original)}
        assertCode("FORBIDDEN") {_ = try call("orchestrator_designation_apply_answer",input,owner)}
        assertCode("INVALID_INPUT") {
            _ = try call("orchestrator_designation_apply_answer",input.merging(["session_id":other.sessionID!]) {_,new in new},original)
        }
        let first = try call("orchestrator_designation_apply_answer",input,original,firstCommand)
        XCTAssertEqual(first["status"] as? String,"designated_from_answer")
        XCTAssertEqual(first["session_id"] as? String,original.sessionID)
        XCTAssertEqual(first["request_id"] as? String,request["id"] as? String)
        XCTAssertEqual(first["response_id"] as? String,answer["id"] as? String)
        XCTAssertFalse(bool(first,"already_applied"))
        XCTAssertFalse(bool(try call("orchestrator_designation_apply_answer",input,original,firstCommand),"already_applied"))
        XCTAssertTrue(bool(try call("orchestrator_designation_apply_answer",input,original),"already_applied"))
        let projects = try call("service_info",[:],original)
        XCTAssertEqual(Set(strings(projects,"project_ids")),Set([original.projectIDs[0],targetID,archivedID]))
        XCTAssertEqual(projects["role"] as? String,"worker")
        XCTAssertEqual(try call("task_get",["project_id":targetID,"task_id":targetTicket["id"]!],original)["id"] as? String,targetTicket["id"] as? String)
        let note = try call("message_send",["project_id":archivedID,"task_id":archivedTicket["id"]!,"body":"Archived project fixture."],original)
        XCTAssertEqual(note["origin"] as? String,"agent")
        XCTAssertEqual(note["project_id"] as? String,archivedID)
        assertCode("FORBIDDEN") {_ = try call("human_request_answer",[:],original)}
        assertCode("FORBIDDEN") {_ = try call("checklist_orchestrator_set",[:],original)}
        assertCode("FORBIDDEN") {_ = try call("snapshot",[:],original)}
        let settings = try call("checklist_orchestrator_get")
        let designation = try XCTUnwrap(settings["designation"] as? JSON)
        let confirmation = try XCTUnwrap(designation["owner_confirmation"] as? JSON)
        XCTAssertEqual(confirmation["source"] as? String,"owner_answer")
        XCTAssertEqual(confirmation["answer_text"] as? String,words)
        XCTAssertEqual(confirmation["answered_at"] as? String,answer["created_at"] as? String)
        let history = try call("history_list",["project_id":home["id"]!,"task_id":homeTicket["id"]!],original)
        let applyEvents = (history["events"] as? [JSON] ?? []).filter {$0["kind"] as? String == "checklist_orchestrator_answer_applied"}
        XCTAssertEqual(applyEvents.count,1)
        XCTAssertEqual(applyEvents.first?["actor"] as? String,original.principal)
        XCTAssertEqual((applyEvents.first?["data"] as? JSON)?["origin"] as? String,"agent")

        var reconnected = original
        reconnected.installation = "fixture-native/" + uuid()
        _ = try call("session_register",["project_id":home["id"]!,"session_id":original.sessionID!,
            "installation":reconnected.installation,"execution_domain":reconnected.executionDomain!])
        assertCode("FORBIDDEN") {_ = try call("task_list",["project_id":targetID],reconnected)}
        XCTAssertFalse(bool(try call("orchestrator_designation_apply_answer",input,reconnected),"already_applied"))
        XCTAssertNoThrow(try call("task_list",["project_id":targetID],reconnected))
        let current = try call("checklist_orchestrator_get")
        _ = try call("checklist_orchestrator_set",["action":"revoke","expected_revision":current["revision"]!])
        assertCode("FORBIDDEN") {_ = try call("task_list",["project_id":targetID],reconnected)}
        assertOrchestratorAnswerRefusal("revoked_after_answer",input,reconnected)
        XCTAssertEqual(strings(try call("service_info",[:],other),"project_ids"),[targetID])
        // A fresh answer recorded after the revocation can grant again, even in the same wall-clock second.
        let newRequest = try orchestratorRequest(reconnected,ticket:homeTicket,superseding:answer)
        let newAnswer = try answerOrchestratorRequest(newRequest,answers:[["question_id":"scope","option_ids":["all"]]])
        XCTAssertFalse(bool(try call("orchestrator_designation_apply_answer",orchestratorAnswerInput(newRequest,newAnswer),reconnected),"already_applied"))
        assertOrchestratorAnswerRefusal("revoked_after_answer",input,reconnected)
    }

    func testCL532ApplyAnswerRefusalReasonsAndLegacyProvenance() throws {
        let home = try orchestratorProject("Refusal home"), worker = try orchestratorWorker(home,label:"requester")
        let other = try orchestratorWorker(home,label:"other worker"), ticket = try task(home)
        let request = try orchestratorRequest(worker,ticket:ticket)
        let answer = try answerOrchestratorRequest(request,answers:[["question_id":"scope","option_ids":["all"]]])
        let input = orchestratorAnswerInput(request,answer)
        assertOrchestratorAnswerRefusal("request_not_in_project",input.merging(["request_id":uuid()]) {_,new in new},worker)
        assertOrchestratorAnswerRefusal("request_not_created_by_caller",input,other)
        assertOrchestratorAnswerRefusal("response_not_on_request",input.merging(["response_id":uuid()]) {_,new in new},worker)
        let requestID = try XCTUnwrap(request["id"] as? String)
        func changeRequest(_ change: (inout JSON, inout JSON) -> Void) throws {
            try router.dbQueue.write {db in
                var saved = try router.record(db,requestID,type:"request"),first = answer
                change(&saved,&first)
                if (saved["responses"] as? [JSON])?.count != 2 {saved["responses"] = [first]}
                try router.save(db,saved,type:"request")
            }
        }
        try changeRequest {_, response in response["origin"] = "agent"}
        assertOrchestratorAnswerRefusal("response_not_from_owner",input,worker)
        try changeRequest {_, response in response["complete"] = false}
        assertOrchestratorAnswerRefusal("answer_not_complete",input,worker)
        try changeRequest {_, response in response["form_revision"] = int(answer,"form_revision") - 1}
        assertOrchestratorAnswerRefusal("answer_for_old_form",input,worker)
        try changeRequest {_, response in response["form_identity"] = "other-form"}
        assertOrchestratorAnswerRefusal("answer_for_old_form",input,worker)
        try changeRequest {saved, response in
            saved["responses"] = [response,response.merging(["id":uuid()]) {_,new in new}]
        }
        assertOrchestratorAnswerRefusal("answer_superseded",input,worker)
        try changeRequest {saved, response in saved["responses"] = [response];response["created_at"] = "undated"}
        assertOrchestratorAnswerRefusal("answer_time_unknown",input,worker)
        try changeRequest {saved, _ in saved["requester"] = "another-installation:" + worker.sessionID!}
        assertOrchestratorAnswerRefusal("answer_from_other_installation",input,worker)
        try changeRequest {saved, _ in saved["requester"] = worker.principal}
        try router.dbQueue.write {db in
            try db.execute(sql:"UPDATE events SET data=json_set(data,'$.answer_store_binding','foreign') WHERE kind='human_request_answered'")
        }
        assertOrchestratorAnswerRefusal("answer_from_other_installation",input,worker)
        try router.dbQueue.write {db in
            // Model the historical event shape used before answer-store binding.
            try db.execute(sql:"UPDATE events SET data=json_remove(data,'$.answer_store_binding','$.answer_store_incarnation') WHERE kind='human_request_answered'")
            try db.execute(sql:"INSERT INTO metadata(key,value) VALUES ('restore_receipt',?)",
                           arguments:[try jsonString(["restored_at":"2099-01-01T00:00:00Z"])])
        }
        assertOrchestratorAnswerRefusal("answer_from_other_installation",input,worker)
        try router.dbQueue.write {db in
            try db.execute(sql:"UPDATE metadata SET value=? WHERE key='restore_receipt'",
                           arguments:[try jsonString(["restored_at":"2020-01-01T00:00:00Z"])])
        }
        _ = try call("session_update",["project_id":home["id"]!,"session_id":worker.sessionID!,"expected_revision":1,"state":"ended"])
        assertOrchestratorAnswerRefusal("session_not_registered",input,worker)
        _ = try call("session_register",["project_id":home["id"]!,"session_id":worker.sessionID!,"state":"connected"])
        _ = try designateOrchestrator(other)
        assertOrchestratorAnswerRefusal("newer_designation_exists",input,worker)
        let newerRequest = try orchestratorRequest(worker,ticket:ticket,superseding:answer)
        let newerAnswer = try answerOrchestratorRequest(newerRequest,answers:[["question_id":"scope","option_ids":["all"]]])
        try router.dbQueue.write {db in
            try db.execute(sql:"UPDATE events SET data=json_remove(data,'$.answer_store_binding','$.answer_store_incarnation') WHERE kind='human_request_answered'")
        }
        let legacy = orchestratorAnswerInput(newerRequest,newerAnswer)
        XCTAssertEqual(try call("orchestrator_designation_apply_answer",legacy,worker)["status"] as? String,"designated_from_answer")
        try router.closeStore()
        router = try CommandRouter(root:directory,serviceLease:nil,cliCommand:"synthetic",
            providerPlugins:.bundled,automaticBackupRetentionTrashRoot:nil,fixtureTrackEpicReferences:false,
            openingCheck:StoreOpeningCheck {_ in})
        assertOrchestratorAnswerRefusal("answer_from_other_installation",legacy,worker)
    }

    func testCL532ApplyAnswerRejectsScopeWithoutAuthorization() throws {
        let home = try orchestratorProject("Scope is not authorization")
        let worker = try orchestratorWorker(home,label:"requester")
        let ticket = try task(home)
        let cases: [(prompt: String, question: JSON, answer: JSON)] = [
            ("Which projects should I clean up?", ["type":"text"], ["text":"All projects"]),
            ("Where should the scheduled work run?", ["type":"choice",
                "options":[["id":"scope","label":"Every project"]]], ["option_ids":["scope"]]),
            ("Should I rerun the tests everywhere?", ["type":"text"], ["text":"Yes, all projects"]),
            ("Which files should I inventory?", ["type":"choice","allow_custom":true,"options":[] as [JSON]],
                ["custom_text":"Everything in all projects"]),
            ("What access should this session have?", ["type":"text"], ["text":"All projects"]),
            ("Do you authorize this session to access every project?", ["type":"text"], ["text":"Access to every project"]),
            ("Should access reach all projects?", ["type":"text"], ["text":"Grant access to all projects"]),
            ("Who should have access?", ["type":"text"], ["text":"The orchestrator, all projects"])
        ]
        for (index, fixture) in cases.enumerated() {
            let question = fixture.question.merging(["id":"scope","prompt":fixture.prompt]) {_,new in new}
            let request = try orchestratorRequest(worker,ticket:ticket,questions:[question],caseNumber:index)
            let input = fixture.answer.merging(["question_id":"scope"]) {_,new in new}
            let answer = try answerOrchestratorRequest(request,answers:[input])
            assertOrchestratorAnswerRefusal("no_grant_in_answer",orchestratorAnswerInput(request,answer),worker)
        }
        XCTAssertTrue(try call("checklist_orchestrator_get")["designation"] is NSNull)
    }

    func testCL532ApplyAnswerRecognizesOnlyAnUnqualifiedGrant() throws {
        let home = try orchestratorProject("Grant grammar"), worker = try orchestratorWorker(home,label:"requester")
        let ticket = try task(home)
        let refused = ["not now","keep","no","Do not grant access to all projects","Not every project",
                       "Allow access to all projects except one","All projects?","I am considering every project",
                       "All projects, but only after review","All projects are archived",
                       "Do not give this session access to every project.",
                       "The Checklist orchestrator should not have access to all projects.",
                       "Grant this session access to all projects if the tests pass.",
                       "If the tests pass, give the orchestrator access to every project.",
                       "Give this session access to every project except one."]
        for (index,words) in refused.enumerated() {
            let request = try orchestratorRequest(worker,ticket:ticket,caseNumber:index)
            let answer = try answerOrchestratorRequest(request,answers:[["question_id":"scope","custom_text":words]])
            assertOrchestratorAnswerRefusal("no_grant_in_answer",orchestratorAnswerInput(request,answer),worker)
        }
        let questions = ["Which project access should be denied?","Which projects should the orchestrator access?"]
        for (index,prompt) in questions.enumerated() {
            let label = index == 0 ? "All projects" : "Grant this session access to all projects."
            let request = try orchestratorRequest(worker,ticket:ticket,questions:[
                ["id":"scope","type":"choice","prompt":prompt,"multiple":true,
                 "options":[["id":"all","label":label],["id":"no","label":"No"]]]
            ],caseNumber:refused.count + index)
            let selected = prompt.contains("denied") ? ["all"] : ["all","no"]
            let answer = try answerOrchestratorRequest(request,answers:[["question_id":"scope","option_ids":selected]])
            assertOrchestratorAnswerRefusal("no_grant_in_answer",orchestratorAnswerInput(request,answer),worker)
        }
        let grants = ["Yes, allow this session access to every project.",
                      "The Checklist orchestrator should have access to all projects.",
                      "The orchestrator gets full access across all projects.",
                      "You can use every project.",
                      "Give this session access to every project."]
        for (index, grant) in grants.enumerated() {
            let request = try orchestratorRequest(worker,ticket:ticket,questions:[
                ["id":"scope","type":"text","prompt":"Which projects should the orchestrator access?"]
            ],caseNumber:refused.count + questions.count + index)
            let answer = try answerOrchestratorRequest(request,answers:[["question_id":"scope","text":grant]])
            XCTAssertEqual(try call("orchestrator_designation_apply_answer",orchestratorAnswerInput(request,answer),worker)["status"] as? String,"designated_from_answer")
        }
    }
}
