import Foundation
import GRDB
import XCTest
@testable import ChecklistCore

final class MediaIntakeCases: XCTestCase {
    func testFrozenIntakeAndPublication() throws {
        let fixture = try IntakeReference()
        defer { try? fixture.router.closeStore() }
        let trace = try fixture.frozen()
        try fixture.compare(trace, prefix: "frozen")
    }

    func testSelectedFileRemovalFence() throws {
        let fixture = try IntakeReference()
        defer { try? fixture.router.closeStore() }
        let trace = try fixture.selectedFileFence()
        try fixture.compare(trace, prefix: "fence")
    }
}

private final class IntakeReference {
    let directory: URL
    let input: JSON
    let router: CommandRouter
    let owner: Caller
    let worker: Caller
    let project: String
    let foreign: String

    init() throws {
        guard let path = ProcessInfo.processInfo.environment["CHECKLIST_3GB_RUN"] else {
            throw XCTSkip("Run through the 3Gb differential reference")
        }
        let directory = URL(fileURLWithPath:path,isDirectory:true).resolvingSymlinksInPath()
        self.directory = directory
        self.input = try XCTUnwrap(JSONSerialization.jsonObject(with:Data(contentsOf:directory.appendingPathComponent("intake.json"))) as? JSON)
        let root = directory.appendingPathComponent("store-" + uuid(),isDirectory:true)
        try FileManager.default.createDirectory(at:root,withIntermediateDirectories:false)
        let router = try CommandRouter(root:root)
        let owner = Caller(role:"owner",installation:"fixture-3gb-owner",projectIDs:[])
        self.router = router;self.owner = owner
        func create(_ label: String) throws -> (String, URL) {
            let workspace = root.appendingPathComponent(label,isDirectory:true)
            try FileManager.default.createDirectory(at:workspace,withIntermediateDirectories:false)
            let result = try router.handle(method:"project_create",
                params:["command_id":uuid(),"name":label,"root_path":workspace.path],caller:owner)
            return (try XCTUnwrap((result["data"] as? JSON)?["id"] as? String),workspace)
        }
        let (home, workspace) = try create("Media destination")
        project = home
        foreign = try create("Foreign media source").0
        let session = uuid()
        _ = try router.handle(method:"session_register",params:["command_id":uuid(),"project_id":home,
            "provider":"codex","label":"3Gb synthetic worker","session_id":session,"workspace":workspace.path],caller:owner)
        worker = Caller(role:"worker",installation:"fixture-3gb-worker",projectIDs:[home],sessionID:session,workspace:workspace.path)
    }

    func frozen() throws -> JSON {
        var trace: JSON = [:]
        let type = try makeType()
        let round = try createRound(type, "Frozen intake")
        let initial = try media("media_intake_preview",["round_id":round["id"]!,"text":input["text"]!],worker:true)
        let rows = try XCTUnwrap(initial["rows"] as? [JSON])
        XCTAssertEqual(rows.count,4)
        XCTAssertEqual(rows[0]["sha256"] as? String,input["sha256_first"] as? String)
        XCTAssertEqual(rows[1]["text"] as? String,"=1+2")
        XCTAssertEqual(rows[3]["source_index"] as? Int,4)
        trace["duplicate_status"] = rows[2]["status"]
        trace["capture_before_confirm"] = try refused {try capture(initial,[rows[0]["id"]!])}
        let revised = try media("media_intake_revise",["intake_id":initial["id"]!,"expected_revision":initial["revision"]!,
            "resolutions":[["row_id":rows[2]["id"]!,"disposition":"skip"]]],worker:true)
        XCTAssertNotEqual(initial["plan_id"] as? String,revised["plan_id"] as? String)
        XCTAssertEqual(initial["row_ids"] as? [String],revised["row_ids"] as? [String])
        let confirmed = try confirm(revised)
        trace["capture_duplicates"] = try refused {try capture(confirmed,[rows[0]["id"]!,rows[0]["id"]!])}
        let partial = try capture(confirmed,[rows[0]["id"]!])
        trace["partial"] = partial["state"]
        let onlyCaptured = try publication(round)
        trace["publish_incomplete"] = try refused {try media("media_round_publish",onlyCaptured)}
        let captured = try capture(partial,[rows[3]["id"]!,rows[1]["id"]!])
        trace["ready"] = captured["state"]
        XCTAssertEqual(captured["committed_row_ids"] as? [String],[rows[0],rows[1],rows[3]].compactMap {$0["id"] as? String})

        let intent = try publication(round)
        var wrong = intent
        var entries = try XCTUnwrap(intent["items"] as? [JSON])
        entries[0]["review_basis_signature"] = String(repeating:"0",count:64)
        wrong["items"] = entries
        trace["stale_basis"] = try refused {try media("media_round_publish",wrong)}
        let command = uuid()
        let published = try media("media_round_publish",intent,command:command)
        let replay = try media("media_round_publish",intent,command:command)
        XCTAssertEqual(published["manifest_id"] as? String,replay["manifest_id"] as? String)
        trace["published"] = published["state"]
        let publishedManifest = try router.dbQueue.read { db in
            try router.scoped(db,XCTUnwrap(published["manifest_id"] as? String),project,type:"media_round_manifest")
        }
        trace["published_items"] = try XCTUnwrap(publishedManifest["items"] as? [JSON]).count

        let tsvRound = try createRound(type,"Literal TSV")
        let tsv = try media("media_intake_preview",["round_id":tsvRound["id"]!,"tsv":input["tsv"]!,
            "mapping":["input":"tsv","assignments":[["field_id":"votes","source":["kind":"column","column_id":"votes"]]]]],worker:true)
        let tsvRow = try XCTUnwrap((tsv["rows"] as? [JSON])?.first)
        XCTAssertEqual(tsvRow["text"] as? String,"=1+2")
        XCTAssertEqual((tsvRow["metadata"] as? JSON)?["votes"] as? Double,2.5)
        let accepted = try confirm(tsv)
        _ = try capture(accepted,try XCTUnwrap(accepted["row_ids"] as? [String]))
        var workerIntent = try publication(tsvRound)
        let workerRound = try media("media_round_get",["round_id":tsvRound["id"]!],worker:true)
        workerIntent["observed_context_token"] = workerRound["observed_context_token"]
        try policy("owner_only")
        trace["owner_only_worker"] = try refused {try media("media_round_publish",workerIntent,worker:true)}
        try policy("allowed")
        trace["allowed_worker"] = try media("media_round_publish",workerIntent,worker:true)["state"]
        return trace
    }

    func selectedFileFence() throws -> JSON {
        let type = try makeType()
        let round = try createRound(type,"Selected file epochs")
        let text = try XCTUnwrap(input["selected_text"] as? String)
        var trace: JSON = [:]
        for (scope,key) in [(project,"selected_same_project"),(foreign,"selected_foreign_project")] {
            let task = try call("task_create",["project_id":scope,"title":"Synthetic source attachment"])
            let source = directory.appendingPathComponent(uuid() + ".txt")
            try Data(text.utf8).write(to:source,options:.withoutOverwriting)
            let attachment = try call("attachment_add",["project_id":scope,"task_id":task["id"]!,"path":source.path])
            let removal = try preparePurge(scope,task)
            let lane = DispatchQueue(label:"checklist.3gb.selected.\(key)")
            router.configureCommandOperations(on:lane)
            let entered = DispatchSemaphore(value:0), release = DispatchSemaphore(value:0)
            router.mediaIntakePreviewPreparationProbe = { prepared in
                XCTAssertTrue(prepared.encodedResult.contains("Exact selected bytes"))
                entered.signal()
                guard release.wait(timeout:.now() + 20) == .success else { throw CoreError("TEST_TIMEOUT","Reference preview was not released.") }
            }
            defer {
                release.signal()
                lane.sync {}
                router.mediaIntakePreviewPreparationProbe = nil
            }
            let accepted = try call("media_intake_preview",
                ["project_id":project,"round_id":round["id"]!,"sources":[["path":attachment["path"]!]]])
            XCTAssertEqual(entered.wait(timeout:.now() + 10),.success)
            let purged = try router.executeBackupQueuedWrite(method:"task_purge",params:removal,caller:owner)
            XCTAssertEqual(((purged["data"] as? JSON)?["task"] as? JSON)?["purged"] as? Bool,true)
            release.signal();lane.sync {}
            let selector: JSON = ["project_id":project,"operation_id":try XCTUnwrap(accepted["operation_id"])]
            trace[key] = try refused {try call("operation_get",selector)}
            try router.dbQueue.read { db in
                for family in ["media_intake","media_intake_row","media_intake_plan"] {
                    XCTAssertTrue(try router.records(db,type:family,project:project).isEmpty)
                }
            }
        }

        let task = try call("task_create",["project_id":foreign,"title":"Foreign literal control"])
        let removal = try preparePurge(foreign,task)
        let lane = DispatchQueue(label:"checklist.3gb.literal")
        router.configureCommandOperations(on:lane)
        let command = uuid()
        let operation = CommandRouter.commandOperationID(principal:owner.principal,command:command)
        let entered = DispatchSemaphore(value:0), release = DispatchSemaphore(value:0)
        router.commandOperations.publicationProbe = { id in
            guard id == operation else {return}
            entered.signal()
            XCTAssertEqual(release.wait(timeout:.now() + 20),.success)
        }
        defer {
            release.signal()
            lane.sync {}
            router.commandOperations.publicationProbe = nil
        }
        let accepted = try call("media_intake_preview",["project_id":project,"round_id":round["id"]!,"text":text],command:command)
        XCTAssertEqual(entered.wait(timeout:.now() + 10),.success)
        _ = try router.executeBackupQueuedWrite(method:"task_purge",params:removal,caller:owner)
        release.signal();lane.sync {}
        let result = try call("operation_get",["project_id":project,"operation_id":try XCTUnwrap(accepted["operation_id"])])
        XCTAssertEqual(result["state"] as? String,"succeeded")
        trace["literal_foreign_project"] = ((result["result"] as? JSON)?["data"] as? JSON)?["state"]

        let positive = try createRound(type, "An exact selected original")
        let file = directory.appendingPathComponent("exact-selected.txt")
        try Data(text.utf8).write(to:file,options:.withoutOverwriting)
        let intake = try media("media_intake_preview",["round_id":positive["id"]!,"sources":[["path":file.path]]])
        let initialRow = try XCTUnwrap((intake["rows"] as? [JSON])?.first)
        let plan = try XCTUnwrap(intake["plan"] as? JSON)
        let confirmed = try media("media_intake_confirm",["intake_id":intake["id"]!,
            "expected_revision":intake["revision"]!,"plan_id":plan["id"]!,"plan_digest":plan["digest"]!])
        let captured = try media("media_intake_capture",["intake_id":intake["id"]!,
            "expected_revision":confirmed["revision"]!,"plan_id":plan["id"]!,"row_ids":[initialRow["id"]!]])
        let row = try XCTUnwrap((captured["rows"] as? [JSON])?.first)
        let candidate = try router.dbQueue.read { db in
            try router.scoped(db,XCTUnwrap(row["candidate_id"] as? String),project,type:"media_candidate")
        }
        let slot = try XCTUnwrap((candidate["slots"] as? [JSON])?.first)
        XCTAssertEqual(slot["text"] as? String,text)
        trace["selected_text_sha256"] = slot["sha256"]
        trace["selected_text_published"] = try media("media_round_publish",publication(positive))["state"]
        return trace
    }

    private func preparePurge(_ scope: String,_ task: JSON) throws -> JSON {
        let current = try call("task_get",["project_id":scope,"task_id":task["id"]!])
        let trash = try call("task_archive",["project_id":scope,"task_id":task["id"]!,
            "expected_revision":current["revision"]!,"action":"trash"])
        var args: JSON = ["project_id":scope,"task_id":task["id"]!,"expected_revision":trash["revision"]!,"command_id":uuid()]
        let preview = try router.executeBackupQueuedWrite(method:"task_purge_preview",params:args,caller:owner)
        args["preview_digest"] = try XCTUnwrap((preview["data"] as? JSON)?["digest"])
        args["command_id"] = uuid()
        return args
    }

    func compare(_ trace: JSON,prefix: String) throws {
        let expected = try XCTUnwrap(input["trace"] as? JSON)
        XCTAssertEqual(trace.count,prefix == "frozen" ? 11 : 5)
        for (key,value) in trace {
            XCTAssertEqual(try jsonString([value]),try jsonString([XCTUnwrap(expected[key])]),key)
        }
        let bytes = try JSONSerialization.data(withJSONObject:trace,options:.sortedKeys)
        try bytes.write(to:directory.appendingPathComponent("3Gb-\(prefix).json"),options:.withoutOverwriting)
        print("3Gb \(prefix) trace SHA-256 \(ChecklistCore.hash(bytes))")
    }

    private func makeType() throws -> JSON {
        let schema: JSON = ["schema_version":1,"id":"server-owned","name":"Text",
            "fields":[["id":"votes","kind":"number"]],"slots":[["id":"text","kind":"text","required":true]],
            "layout":["kind":"text_compare","primary_slot_id":"text"],"max_candidates":4]
        let type = try media("media_type_create",["title":"Text","schema":schema])
        let draft = try router.executeMediaCommand(method:"media_type_get",
            params:["project_id":project,"type_id":type["id"]!],caller:owner)
        return try media("media_type_adopt",["type_id":draft["id"]!,"type_revision_id":draft["draft_revision_id"]!,
            "expected_revision":draft["revision"]!,"observed_type_token":draft["observed_type_token"]!])
    }

    private func createRound(_ type: JSON,_ title: String) throws -> JSON {
        try media("media_round_create",["type_id":type["id"]!,"title":title])
    }

    private func confirm(_ intake: JSON) throws -> JSON {
        let plan = try XCTUnwrap(intake["plan"] as? JSON)
        return try media("media_intake_confirm",["intake_id":intake["id"]!,"expected_revision":intake["revision"]!,
            "plan_id":intake["plan_id"]!,"plan_digest":plan["digest"]!],worker:true)
    }

    private func capture(_ intake: JSON,_ ids: [Any]) throws -> JSON {
        try media("media_intake_capture",["intake_id":intake["id"]!,"expected_revision":intake["revision"]!,
            "plan_id":intake["plan_id"]!,"row_ids":ids],worker:true)
    }

    private func publication(_ round: JSON) throws -> JSON {
        let preview = try media("media_publication_preview",["round_id":round["id"]!])
        let round = try XCTUnwrap(preview["round"] as? JSON)
        let fields = Set(["item_id","expected_revision","target_id","review_basis_signature"])
        let items = try XCTUnwrap(preview["items"] as? [JSON]).map {$0.filter {fields.contains($0.key)}}
        return ["round_id":round["id"]!,"expected_revision":round["revision"]!,
            "observed_context_token":round["observed_context_token"]!,"items":items]
    }

    private func policy(_ mode: String) throws {
        try router.dbQueue.write { db in
            var project = try router.record(db,self.project,type:"project")
            var policy = project["policy"] as? JSON ?? [:]
            policy["agent_rule_changes"] = mode
            project["policy"] = policy
            try router.save(db,project,type:"project")
        }
    }

    private func media(_ method: String,_ params: JSON,worker asWorker: Bool = false,command: String = uuid()) throws -> JSON {
        var args = params
        args["project_id"] = project
        if !CommandRouter.mediaWorkerReads.contains(method) {args["command_id"] = command}
        if asWorker {return try router.executeMediaWorkerChannel(method:method,params:args,caller:worker)}
        return try router.executeMediaOwnerChannel(method:method,params:args,caller:owner)
    }

    private func call(_ method: String,_ params: JSON,command: String = uuid()) throws -> JSON {
        var args = params
        if !CommandRouter.readMethods.contains(method) {args["command_id"] = command}
        if method == "task_create" {
            let project = try XCTUnwrap(args["project_id"])
            let epic = try call("epic_create",["project_id":project,"name":"Fixture " + uuid()])
            args["epic_id"] = epic["id"]
        }
        let reply = try method == "attachment_add"
            ? router.executeBackupQueuedWrite(method:method,params:args,caller:owner)
            : router.handle(method:method,params:args,caller:owner)
        return try XCTUnwrap(reply["data"] as? JSON)
    }

    private func refused(_ work: () throws -> JSON) throws -> String {
        do {
            _ = try work()
            XCTFail("Expected command refusal")
            return "unexpected success"
        } catch let error as CoreError {
            return error.code
        }
    }
}
