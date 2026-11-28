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

    private func orchestratorWorker(_ project: JSON, label: String) throws -> Caller {
        let id = try XCTUnwrap(project["id"] as? String)
        let root = try XCTUnwrap(project["root_path"] as? String)
        let sessionID = UUID().uuidString.lowercased()
        let installation = "fixture-" + label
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
