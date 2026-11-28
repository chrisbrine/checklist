import Foundation
import XCTest
@testable import ChecklistCore

final class BackupMissingAttentionTests: XCTestCase {
    private let attentionField = "backup_missing_attachment_attention"

    private func data(_ f: StorageFixture, _ method: String, _ params: JSON = [:], caller: Caller? = nil) throws -> JSON {
        let reply = try f.call(method, params, caller: caller)
        return try XCTUnwrap(reply["data"] as? JSON)
    }

    private func worker(_ f: StorageFixture, project: JSON, workspace: URL) throws -> Caller {
        let id = try XCTUnwrap(project["id"] as? String)
        let session = try data(f,"session_register",["project_id":id,"role":"worker","provider":"codex",
            "label":"Backup fixture worker","installation":"backup-attention-worker","workspace":workspace.path])
        return Caller(role:"worker",installation:"backup-attention-worker",projectIDs:[id],
                      sessionID:try XCTUnwrap(session["id"] as? String),workspace:workspace.path)
    }

    private func add(_ f: StorageFixture, project: JSON, task: JSON, name: String, byte: UInt8) throws -> JSON {
        let source = f.workspace.appendingPathComponent(name)
        try Data([byte]).write(to:source)
        return try data(f,"attachment_add",["project_id":project["id"]!,"task_id":task["id"]!,"path":source.path])
    }

    private func refusedBackup(_ f: StorageFixture, attachment: JSON, label: String) throws -> JSON {
        XCTAssertThrowsError(try data(f,"backup_create",["path":f.base.appendingPathComponent(label).path])) {
            let failure = $0 as? CoreError
            XCTAssertEqual(failure?.code,"BACKUP_IO_ERROR")
            XCTAssertEqual(failure?.details["attachment_id"] as? String,attachment["id"] as? String)
        }
        return try XCTUnwrap(data(f,"storage_status")[attentionField] as? JSON)
    }

    func testOwnerDismissesTheExactFailureAcrossRetriesAndVerifiedBackupClearsIt() throws {
        let f = try StorageFixture(fast:true),project = try f.project(),task = try f.task(project)
        let first = try add(f,project:project,task:task,name:"missing-first.bin",byte:1)
        let other = try add(f,project:project,task:task,name:"missing-other.bin",byte:2)
        let firstPath = URL(fileURLWithPath:try XCTUnwrap(first["path"] as? String))
        let otherPath = URL(fileURLWithPath:try XCTUnwrap(other["path"] as? String))
        let firstRetained = f.base.appendingPathComponent("first-retained")
        let otherRetained = f.base.appendingPathComponent("other-retained")
        try FileManager.default.moveItem(at:firstPath,to:firstRetained)
        let failure = try refusedBackup(f,attachment:first,label:"missing-attempt")
        let failureID = try XCTUnwrap(failure["failure_id"] as? String)
        XCTAssertEqual((try data(f,"service_info")[attentionField] as? JSON)?["failure_id"] as? String,failureID)

        let agent = try worker(f,project:project,workspace:f.workspace)
        XCTAssertNil(try data(f,"service_info",caller:agent)[attentionField])
        XCTAssertFalse((try data(f,"tool_catalog",caller:agent)["tools"] as? [JSON] ?? []).contains {
            $0["name"] as? String == "backup_attention_dismiss"
        })
        let dismiss: JSON = ["failure_id":failureID]
        XCTAssertThrowsError(try data(f,"backup_attention_dismiss",dismiss,caller:agent)) {
            XCTAssertEqual(($0 as? CoreError)?.code,"FORBIDDEN")
        }
        let receipt = try data(f,"backup_attention_dismiss",dismiss)
        let dismissal = try XCTUnwrap(receipt["dismissal"] as? JSON)
        XCTAssertEqual(dismissal["origin"] as? String,"human_ui")
        XCTAssertEqual(dismissal["actor"] as? String,f.owner.principal)
        XCTAssertEqual(try jsonString(data(f,"backup_attention_dismiss",dismiss)),try jsonString(receipt))
        XCTAssertTrue(try data(f,"service_info")[attentionField] is NSNull)
        let history = try data(f,"history_list",["project_id":project["id"]!,"task_id":task["id"]!])
        let events = (history["events"] as? [JSON] ?? []).filter { $0["kind"] as? String == "backup_missing_attachment_attention_dismissed" }
        XCTAssertEqual(events.count,1)
        XCTAssertEqual(events.first?["actor"] as? String,f.owner.principal)
        XCTAssertEqual((events.first?["data"] as? JSON)?["origin"] as? String,"human_ui")

        try f.reopen()
        let repeated = try refusedBackup(f,attachment:first,label:"same-failure")
        XCTAssertNotEqual(repeated["command_id"] as? String,failure["command_id"] as? String)
        XCTAssertEqual(repeated["failure_id"] as? String,failureID)
        XCTAssertEqual((repeated["dismissal"] as? JSON)?["dismissed_at"] as? String,dismissal["dismissed_at"] as? String)
        XCTAssertTrue(try data(f,"service_info")[attentionField] is NSNull)

        f.router!.recordBackupAttention(command:uuid(),error:CoreError("BACKUP_DEADLINE_EXCEEDED","Fixture deadline",
            details:["reason":"snapshot_deadline","next_step":"Retry the backup."]))
        XCTAssertEqual((try data(f,"service_info")["backup_capacity_attention"] as? JSON)?["reason"] as? String,"snapshot_deadline")
        XCTAssertTrue(try data(f,"storage_status")[attentionField] is NSNull)
        let firstAgain = try refusedBackup(f,attachment:first,label:"missing-after-different-reason")
        XCTAssertNotEqual(firstAgain["failure_id"] as? String,failureID)
        XCTAssertNil(firstAgain["dismissal"])

        try FileManager.default.moveItem(at:firstRetained,to:firstPath)
        try FileManager.default.moveItem(at:otherPath,to:otherRetained)
        let changed = try refusedBackup(f,attachment:other,label:"different-file")
        XCTAssertNotEqual(changed["failure_id"] as? String,failureID)
        XCTAssertNil(changed["dismissal"])
        XCTAssertEqual((try data(f,"service_info")[attentionField] as? JSON)?["attachment_id"] as? String,other["id"] as? String)
        XCTAssertThrowsError(try data(f,"backup_attention_dismiss",dismiss)) {
            XCTAssertEqual(($0 as? CoreError)?.code,"BACKUP_ATTENTION_CHANGED")
        }

        try FileManager.default.moveItem(at:otherRetained,to:otherPath)
        let verified = try data(f,"backup_create",["path":f.base.appendingPathComponent("verified-recovery").path])
        XCTAssertEqual(verified["status"] as? String,"complete")
        XCTAssertTrue(try data(f,"storage_status")[attentionField] is NSNull)
        XCTAssertTrue(try data(f,"service_info")[attentionField] is NSNull)
    }

    func testManagedDismissalFollowsOnlyTheExactFile() throws {
        let f = try StorageFixture(fast:true),project = try f.project(),task = try f.task(project)
        let capture = uuid()
        let path = "source-captures/project-fixture/" + capture + "/source/docs/readme.md"
        let original: JSON = [
            "reason":"file_missing","next_step":"Recover the file.",
            "family":"source_capture","record_id":capture,"relative_path":path,
            "project_id":project["id"]!,"project_name":project["name"]!,"task_id":task["id"]!,
        ]
        let first = uuid(), retry = uuid(), differentFile = uuid()
        func record(_ command: String, _ details: JSON) {
            f.router!.recordBackupAttention(command:command,error:CoreError("BACKUP_IO_ERROR","Fixture missing file",details:details))
        }
        record(first,original)
        let dismissal = try data(f,"backup_attention_dismiss",["failure_id":first])
        record(retry,original)
        let repeated = try XCTUnwrap(data(f,"storage_status")[attentionField] as? JSON)
        XCTAssertEqual(repeated["command_id"] as? String,retry)
        XCTAssertEqual(repeated["failure_id"] as? String,first)
        XCTAssertEqual(try jsonString(try XCTUnwrap(repeated["dismissal"] as? JSON)),
                       try jsonString(try XCTUnwrap(dismissal["dismissal"] as? JSON)))
        XCTAssertTrue(try data(f,"service_info")[attentionField] is NSNull)

        let otherPath = path + ".other"
        var next = original
        next["relative_path"] = otherPath
        record(differentFile,next)
        let attention = try XCTUnwrap(data(f,"service_info")[attentionField] as? JSON)
        XCTAssertEqual(attention["failure_id"] as? String,differentFile)
        XCTAssertEqual(attention["relative_path"] as? String,otherPath)
        XCTAssertNil(attention["dismissal"])
        XCTAssertThrowsError(try data(f,"backup_attention_dismiss",["failure_id":first])) {
            XCTAssertEqual(($0 as? CoreError)?.code,"BACKUP_ATTENTION_CHANGED")
        }
    }

    func testLegacyAttachmentDismissalSurvivesNamedRetry() throws {
        let f = try StorageFixture(fast:true),project = try f.project(),task = try f.task(project)
        let attachment = try add(f,project:project,task:task,name:"legacy-missing.bin",byte:1)
        let path = URL(fileURLWithPath:try XCTUnwrap(attachment["path"] as? String))
        try FileManager.default.moveItem(at:path,to:f.base.appendingPathComponent("retained-legacy"))
        let old = uuid()
        f.router!.recordBackupAttention(command:old,error:CoreError("BACKUP_IO_ERROR","Fixture legacy file loss",
            details:["reason":"file_missing","next_step":"Recover the file.","project_id":project["id"]!,
                     "attachment_id":attachment["id"]!,"representation":"original"]))
        _ = try data(f,"backup_attention_dismiss",["failure_id":old])
        let named = try refusedBackup(f,attachment:attachment,label:"named-retry-of-legacy-missing")
        XCTAssertEqual(named["family"] as? String,"attachment_original")
        XCTAssertEqual(named["failure_id"] as? String,old)
        XCTAssertEqual((named["dismissal"] as? JSON)?["origin"] as? String,"human_ui")
        XCTAssertTrue(try data(f,"service_info")[attentionField] is NSNull)
    }

    func testManagedReportsMatchExactPathForRequestAndNote() throws {
        let f = try StorageFixture(fast:true),project = try f.project(),task = try f.task(project)
        let agent = try worker(f,project:project,workspace:f.workspace)
        let capture = uuid()
        let path = "source-captures/project-fixture/" + capture + "/source/docs/readme.md"
        let sibling = path + ".other"
        func request(_ report: String) throws -> JSON {
            try data(f,"human_request_create",["project_id":project["id"]!,"task_id":task["id"]!,
                "title":"Backup missing " + report,"blocking":false,
                "questions":[["id":"action","prompt":"How should this file be recovered?"]]],caller:agent)
        }
        let exact = try request(path)
        _ = try request(sibling)
        let note = try data(f,"message_send",["project_id":project["id"]!,"task_id":task["id"]!,
            "body":"The backup refused because the file `" + path + "` is missing."],caller:agent)
        f.router!.recordBackupAttention(command:uuid(),error:CoreError("BACKUP_IO_ERROR","Fixture missing capture",
            details:["reason":"file_missing","next_step":"Recover the file.","family":"source_capture","record_id":capture,
                     "relative_path":path,"project_id":project["id"]!,"task_id":task["id"]!]))
        let linked = try XCTUnwrap(data(f,"service_info")[attentionField] as? JSON)
        XCTAssertEqual(linked["request_id"] as? String,exact["id"] as? String)
        XCTAssertEqual(linked["needs_you_request_id"] as? String,exact["id"] as? String)
        XCTAssertNil(linked["note_id"])

        // A redacted report can identify the exact current attempt by command ID.
        let log = "source-executions/project-fixture/" + uuid() + "/output.log"
        let logCommand = uuid()
        let logNote = try data(f,"message_send",["project_id":project["id"]!,"task_id":task["id"]!,
            "body":"The backup refused due to a missing file. The command ID was " + logCommand + "."],caller:agent)
        f.router!.recordBackupAttention(command:logCommand,error:CoreError("BACKUP_IO_ERROR","Fixture missing execution log",
            details:["reason":"file_missing","next_step":"Recover the file.","family":"source_execution_output","record_id":uuid(),
                     "relative_path":log,"project_id":project["id"]!,"task_id":task["id"]!]))
        let linkedNote = try XCTUnwrap(data(f,"service_info")[attentionField] as? JSON)
        XCTAssertNil(linkedNote["request_id"])
        XCTAssertEqual(linkedNote["note_id"] as? String,logNote["id"] as? String)
        XCTAssertEqual(linkedNote["note_project_id"] as? String,project["id"] as? String)
        XCTAssertNotEqual(linkedNote["note_id"] as? String,note["id"] as? String)
    }

    func testOpenCrossProjectRequestRepresentsFailureAndExactRecordOpensAfterArchive() throws {
        let f = try StorageFixture(fast:true),project = try f.project(),task = try f.task(project)
        let otherWorkspace = f.base.appendingPathComponent("reporting-workspace")
        try FileManager.default.createDirectory(at:otherWorkspace,withIntermediateDirectories:true)
        let reportProject = try data(f,"project_create",["name":"Cross-project reports","key_prefix":"REPORT","root_path":otherWorkspace.path])
        let reportTask = try f.task(reportProject),agent = try worker(f,project:reportProject,workspace:otherWorkspace)
        let file = try add(f,project:project,task:task,name:"render.log",byte:3)
        _ = try add(f,project:project,task:task,name:"other.log",byte:4)
        let projectName = try XCTUnwrap(project["name"] as? String),key = try XCTUnwrap(task["key"] as? String)
        let unrelated = try data(f,"human_request_create",["project_id":reportProject["id"]!,"task_id":reportTask["id"]!,
            "title":"Backup missing in \(projectName) for \(key)9","blocking":false,
            "questions":[["id":"action","prompt":"What should we do for the other ticket?"]]],caller:agent)
        let request = try data(f,"human_request_create",["project_id":reportProject["id"]!,"task_id":reportTask["id"]!,
            "title":"Backup missing an original in \(projectName)","explanation":"Backup is blocked by the missing original on \(key).",
            "questions":[["id":"action","prompt":"How should we recover this file?"]]],caller:agent)
        let siblingRequest = try data(f,"human_request_create",["project_id":reportProject["id"]!,"task_id":reportTask["id"]!,
            "title":"Backup missing other.log in \(projectName) on \(key)","blocking":false,
            "questions":[["id":"action","prompt":"Should we restore the other named file?"]]],caller:agent)
        let id = try XCTUnwrap(request["id"] as? String)
        let original = URL(fileURLWithPath:try XCTUnwrap(file["path"] as? String))
        try FileManager.default.moveItem(at:original,to:f.base.appendingPathComponent("retained-render"))
        _ = try refusedBackup(f,attachment:file,label:"reported-missing")

        let attention = try XCTUnwrap(data(f,"service_info")[attentionField] as? JSON)
        XCTAssertEqual(attention["request_id"] as? String,id)
        XCTAssertEqual(attention["needs_you_request_id"] as? String,id)
        let page = try data(f,"workspace_page",["surface":"requests"])
        let service = try XCTUnwrap(page["service"] as? JSON)
        XCTAssertEqual((service[attentionField] as? JSON)?["needs_you_request_id"] as? String,id)
        XCTAssertEqual((page["rows"] as? [JSON])?.filter {$0["id"] as? String == id}.count,1)

        let snoozed = try data(f,"human_request_snooze",["project_id":reportProject["id"]!,"request_id":id,
            "expected_revision":request["revision"]!,"snoozed":true])
        let hiddenRequest = try XCTUnwrap(data(f,"service_info")[attentionField] as? JSON)
        XCTAssertEqual(hiddenRequest["request_id"] as? String,id)
        XCTAssertEqual(hiddenRequest["request_is_open"] as? Bool,true)
        XCTAssertNil(hiddenRequest["needs_you_request_id"])
        _ = try data(f,"human_request_cancel",["project_id":reportProject["id"]!,"request_id":id,
            "expected_revision":snoozed["revision"]!,"reason":"Report recorded"],caller:agent)
        let closed = try XCTUnwrap(data(f,"service_info")[attentionField] as? JSON)
        XCTAssertEqual(closed["request_id"] as? String,id)
        XCTAssertNil(closed["request_is_open"])
        XCTAssertNil(closed["needs_you_request_id"])
        for report in [unrelated,siblingRequest] {
            _ = try data(f,"human_request_cancel",["project_id":reportProject["id"]!,"request_id":report["id"]!,
                "expected_revision":report["revision"]!,"reason":"Fixture archived"],caller:agent)
        }
        let currentProject = try data(f,"project_settings_get",["project_id":reportProject["id"]!])
        _ = try data(f,"project_archive",["project_id":reportProject["id"]!,"expected_revision":currentProject["revision"]!,"archived":true])
        let detail = try data(f,"workspace_page",["surface":"record","record_id":id])
        XCTAssertEqual((detail["rows"] as? [JSON])?.first?["id"] as? String,id)
    }

    func testAgentNoteIsLinkedAndReadableByExactProjectAndID() throws {
        let f = try StorageFixture(fast:true),project = try f.project(),task = try f.task(project)
        let agent = try worker(f,project:project,workspace:f.workspace)
        let file = try add(f,project:project,task:task,name:"round.log",byte:4)
        let note = try data(f,"message_send",["project_id":project["id"]!,"task_id":task["id"]!,
            "body":"The backup failed because round.log is missing."],caller:agent)
        let id = try XCTUnwrap(note["id"] as? String)
        let original = URL(fileURLWithPath:try XCTUnwrap(file["path"] as? String))
        try FileManager.default.moveItem(at:original,to:f.base.appendingPathComponent("retained-round"))
        _ = try refusedBackup(f,attachment:file,label:"note-missing")
        let attention = try XCTUnwrap(data(f,"service_info")[attentionField] as? JSON)
        XCTAssertNil(attention["request_id"])
        XCTAssertEqual(attention["note_id"] as? String,id)
        XCTAssertEqual(attention["note_project_id"] as? String,project["id"] as? String)
        let detail = try data(f,"workspace_page",["surface":"record","record_id":id,"project_id":project["id"]!])
        let row = try XCTUnwrap((detail["rows"] as? [JSON])?.first)
        XCTAssertEqual(row["record_type"] as? String,"message")
        XCTAssertEqual(row["origin"] as? String,"agent")
        XCTAssertEqual(row["body"] as? String,note["body"] as? String)
    }
}
