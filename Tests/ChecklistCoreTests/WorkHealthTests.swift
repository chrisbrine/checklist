import ChecklistTestSupport
import XCTest
import GRDB
@testable import ChecklistCore

/// Bounded, owned-store tests. No service, model, installation or live ticket is used.
extension EvidenceAuthorityTests {
    private func healthWrite(_ body: (Database) throws -> Void) throws {
        try router.dbQueue.writeWithoutTransaction { db in
            try router.withValidatedDomainTransaction(db) { try body(db); return .commit }
        }
    }
    private func healthTask(_ p: JSON, _ t: JSON) throws -> JSON {
        try call("task_get", ["project_id":p["id"]!, "task_id":t["id"]!])
    }
    private func health(_ p: JSON, _ t: JSON) throws -> JSON {
        try call("work_health_get", ["project_id":p["id"]!, "task_id":t["id"]!])
    }
    private func healthRows(_ type: String, task: JSON) throws -> [JSON] {
        try router.dbQueue.read { try router.scopedTaskRows($0, type:type, task:task) }
    }
    private func ageHealthAttempt(_ a: JSON, by seconds: Double = 1201) throws {
        try healthWrite { db in
            var row = try router.record(db,a["id"] as! String,type:"attempt")
            row["started_at"] = ISO8601DateFormatter().string(from:Date().addingTimeInterval(-seconds))
            try router.save(db,row,type:"attempt")
        }
    }
    private func checkHealth(at date: Date = Date()) throws {
        // Only this deterministic one-page fixture invocation; never a polling loop.
        let result = try router.runWorkHealthChecks(at:date)
        if result["deferred"] as? Bool == true {
            throw CoreError("TEST_HEALTH_DEFERRED","The fixture requires a completed work-health page.",details:result)
        }
    }
    private func respondHealth(_ p: JSON, _ t: JSON, request: String, caller: Caller, progress: String = "Still handling this; awaiting the bounded build") throws -> JSON {
        try call("work_health_respond", ["project_id":p["id"]!, "task_id":t["id"]!, "request_id":request, "expected_revision":healthTask(p,t)["revision"]!, "progress":progress], caller)
    }
    func testWorkHealthInspectionDoesNotReadDisplayOnlyFacts() throws {
        let p = try project(), t = try ready(p), w = try native(p,"health-narrow",domain:"health-narrow")
        _ = try claim(p,t,caller:w)
        var statements: [String] = []
        try router.dbQueue.read { db in
            db.trace { if case .statement(let statement) = $0 { statements.append(statement.expandedSQL) } }
        }
        defer { try? router.dbQueue.read { $0.trace(options:[]) } }
        let result = try router.runWorkHealthChecks()
        XCTAssertEqual(result["inspected"] as? Int,1)
        for family in ["attachment","tag","relation"] {
            XCTAssertFalse(statements.contains { $0.hasPrefix("SELECT") && $0.contains("type='" + family + "'") }, "Health eligibility must not project \(family) display facts")
        }
        XCTAssertNotNil(try health(p,t)["current_target"])
    }

    func testWorkHealthFallbackKeepsExactFactsWithoutDisplayReads() throws {
        let p = try project(), t = try ready(p), prerequisite = try ready(p)
        let w = try native(p,"health-facts",domain:"health-facts")
        _ = try claim(p,t,caller:w)
        try healthWrite { db in
            try router.save(db,["id":uuid(),"project_id":p["id"]!,"source_task_id":t["id"]!,"target_task_id":prerequisite["id"]!,"relation":"depends_on","required":true,"state":"active","revision":1],type:"relation")
        }
        try router.dbQueue.read { db in
            let task = try router.record(db,t["id"] as! String,type:"task")
            let selected = try router.selectedTaskProjectionWithoutHealth(db,task:task)
            let expected = try router.workHealthView(db,task:task,selectedProjection:selected)
            var statements: [String] = []
            db.trace { if case .statement(let statement) = $0 { statements.append(statement.expandedSQL) } }
            let actual = try router.workHealthView(db,task:task)
            db.trace(options:[])
            XCTAssertEqual(try jsonString(actual),try jsonString(expected))
            XCTAssertTrue((actual["known_waits"] as? [JSON] ?? []).contains { $0["kind"] as? String == "dependency" })
            for family in ["attachment","tag"] {
                XCTAssertFalse(statements.contains { $0.hasPrefix("SELECT") && $0.contains("type='" + family + "'") }, "Health response must not render \(family) display facts")
            }
        }
    }

    func testWorkHealthProgressMatchesScopedAttemptTreeAndRefreshesInsertedRows() throws {
        let project = try project(), task = try ready(project), unrelated = try ready(project)
        let worker = try native(project,"health-selected-tree",domain:"health-selected-tree")
        let attempt = try claim(project,task,caller:worker)
        let projectID = try XCTUnwrap(project["id"] as? String)
        let taskID = try XCTUnwrap(task["id"] as? String)
        let unrelatedID = try XCTUnwrap(unrelated["id"] as? String)
        let root = try XCTUnwrap(attempt["id"] as? String)
        let active = uuid(), released = uuid(), inserted = uuid()
        func stamp(_ second: Int) -> String { String(format:"2026-01-01T00:00:%02dZ",second) }
        func fixtureAttempt(_ id: String, project: String, task: String, parent: String?, state: String, second: Int) -> JSON {
            var value: JSON = ["id":id,"project_id":project,"task_id":task,"state":state,
                               "revision":1,"health_progress_at":stamp(second)]
            value["parent_attempt_id"] = parent
            return value
        }
        // Exercise the actual SQLite inserted row ID used by the claim path.
        let originalStatement = router.fixtureStoreStatement
        router.fixtureStoreStatement = nil
        defer {router.fixtureStoreStatement = originalStatement}
        try healthWrite {db in
            var parent = try router.record(db,root,type:"attempt")
            parent["health_progress_at"] = stamp(1)
            try router.save(db,parent,type:"attempt")
            try router.save(db,fixtureAttempt(active,project:projectID,task:taskID,parent:root,state:"active",second:2),type:"attempt")
            try router.save(db,fixtureAttempt(released,project:projectID,task:taskID,parent:active,state:"released",second:3),type:"attempt")
            try router.save(db,fixtureAttempt(uuid(),project:projectID,task:taskID,parent:nil,state:"released",second:55),type:"attempt")
            try router.save(db,fixtureAttempt(uuid(),project:uuid(),task:taskID,parent:root,state:"active",second:56),type:"attempt")
            for second in 30...50 {
                try router.save(db,fixtureAttempt(uuid(),project:projectID,task:unrelatedID,parent:root,state:"active",second:second),type:"attempt")
            }
            let stored = try router.record(db,taskID,type:"task")
            let display: JSON = ["active_attention":true,"prerequisite_blockers":[] as [JSON]]
            func progress() throws -> String {
                let view = try router.workHealthView(db,task:stored,selectedProjection:display)
                XCTAssertEqual(view["last_progress_clock"] as? String,"ticket_attempt")
                return try XCTUnwrap(view["last_progress_at"] as? String)
            }
            let baseline = try progress()
            XCTAssertEqual(baseline,stamp(3))
            let selection = try router.prepareTaskRecordSelection(db,task:stored,types:["attempt"])
            var queries: [String] = []
            db.trace { event in
                if case .statement(let statement) = event,statement.sql.contains("WITH RECURSIVE tree(id,data)") {
                    queries.append(statement.expandedSQL)
                }
            }
            defer {db.trace(nil)}
            try router.withTaskRecordSelectionSnapshot(db,snapshot:selection) {
                XCTAssertEqual(try progress(),baseline)
                var next = fixtureAttempt(inserted,project:projectID,task:taskID,parent:released,state:"active",second:4)
                try router.save(db,next,type:"attempt")
                XCTAssertEqual(try progress(),stamp(4),"The inserted descendant is visible to the prepared claim selection")
                next["health_progress_at"] = stamp(5)
                try router.save(db,next,type:"attempt")
                XCTAssertEqual(try progress(),stamp(5),"An existing attempt write invalidates the prepared selection")
            }
            XCTAssertEqual(try progress(),stamp(5))
            guard queries.count == 4 else {return XCTFail("Expected four traced work-health progress queries")}
            XCTAssertTrue(queries[0].contains("CROSS JOIN json_each"))
            XCTAssertTrue(queries[1].contains("CROSS JOIN json_each"))
            XCTAssertFalse(queries[2].contains("CROSS JOIN json_each"))
            let plan = try Row.fetchAll(db,sql:"EXPLAIN QUERY PLAN " + queries[1])
            XCTAssertTrue(plan.contains {($0["detail"] as String).contains("a USING INTEGER PRIMARY KEY")})
            try db.execute(sql:"INSERT INTO records(id,project_id,type,revision,data) VALUES (?,?,'attempt',1,'{not json')",
                           arguments:[uuid(),projectID])
            XCTAssertEqual(try router.withTaskRecordSelection(db,tasks:[stored]) {try progress()},stamp(5))
        }
    }

    func testWorkHealthPagesYieldAndResumeWithoutSkippingCandidates() throws {
        let p = try project(), template = try ready(p)
        var ids: [String] = []
        try healthWrite { db in
            let status = try XCTUnwrap(router.records(db,type:"status",project:p["id"] as? String).first { $0["category"] as? String == "active" })
            for index in 0..<30 {
                var task = template;let id = uuid();ids.append(id)
                task["id"] = id;task["key"] = "HEALTH-PAGE-\(index)";task["revision"] = 1;task["status_id"] = status["id"]
                try router.save(db,task,type:"task")
            }
        }
        var inspected = 0
        for _ in 0..<3 {
            let page = try router.runWorkHealthChecks()
            XCTAssertEqual(page["scanned"] as? Int,10)
            XCTAssertEqual(page["has_more"] as? Bool,true)
            inspected += page["inspected"] as? Int ?? 0
        }
        let end = try router.runWorkHealthChecks()
        XCTAssertEqual(end["scanned"] as? Int,0);XCTAssertEqual(end["has_more"] as? Bool,false)
        XCTAssertEqual(inspected,30)
        try router.dbQueue.read { db in
            for id in ids { XCTAssertNotNil(try router.record(db,id,type:"task")["work_health"]) }
        }
    }

    func testWorkHealthDefaultsOverridesAndInvalidSettings() throws {
        let p = try project()
        let got = try call("project_settings_get",["project_id":p["id"]!])
        XCTAssertEqual((got["work_health_settings"] as? JSON)?["inactivity_minutes"] as? Int,20)
        XCTAssertEqual((got["work_health_settings"] as? JSON)?["response_grace_minutes"] as? Int,20)
        let configured = try call("project_settings_save",["project_id":p["id"]!,"expected_revision":p["revision"]!,"work_health_settings":["enabled":true,"inactivity_minutes":15,"response_grace_minutes":7]])
        XCTAssertEqual((configured["work_health_settings"] as? JSON)?["inactivity_minutes"] as? Int,15)
        for invalid: Any in [0, -1, 1.5, true, "15", 10081] {
            assertCode("INVALID_INPUT") { _ = try self.call("project_settings_save",["project_id":p["id"]!,"expected_revision":configured["revision"]!,"work_health_settings":["enabled":true,"inactivity_minutes":invalid,"response_grace_minutes":20]]) }
        }
    }
    func testWorkHealthInactivityGraceAckIsNotResponseAndNoAuthorityChange() throws {
        let p = try project(), t = try ready(p), worker = try native(p,"health-worker",domain:"health-A")
        let a = try claim(p,t,files:[["path":"Sources","access":"write"]],caller:worker)
        try checkHealth(); XCTAssertEqual(try health(p,t)["state"] as? String,"current")
        try checkHealth(at:Date().addingTimeInterval(1202))
        let ping = try health(p,t), mid = try XCTUnwrap(ping["request_id"] as? String)
        let delivery = try XCTUnwrap((ping["deliveries"] as? [JSON])?.first)
        XCTAssertEqual(delivery["recipient_session_id"] as? String,worker.sessionID)
        XCTAssertEqual(delivery["state"] as? String,"queued")
        _ = try call("message_ack",["project_id":p["id"]!,"delivery_id":delivery["id"]!,"stage":"acknowledged"],worker)
        try checkHealth(at:Date().addingTimeInterval(2390)); XCTAssertEqual(try health(p,t)["state"] as? String,"awaiting_response")
        try checkHealth(at:Date().addingTimeInterval(2405)); XCTAssertEqual(try health(p,t)["state"] as? String,"no_response")
        try checkHealth(at:Date().addingTimeInterval(3600))
        XCTAssertEqual(try healthRows("message",task:t).filter { ($0["kind"] as? String) == "work_health" }.count,2)
        XCTAssertEqual(try health(p,t)["request_id"] as? String,mid)
        let after = try healthTask(p,t)
        XCTAssertEqual(after["active_attempt_id"] as? String,a["id"] as? String)
        XCTAssertEqual(after["status_category"] as? String,"active")
        var checkpoint = auth(p,a); checkpoint["progress"] = "Actual code complete"
        XCTAssertNoThrow(try call("work_checkpoint",checkpoint,worker),"Timeout never fences the live writer")
    }
    func testWorkHealthDuplicateTicksAndRestartRetainOneRequestAndDeadline() throws {
        let p = try project(), t = try ready(p), w = try native(p,"health-restart",domain:"health-R"), a = try claim(p,t,caller:w)
        try ageHealthAttempt(a); try checkHealth()
        let first = try health(p,t)
        try checkHealth(); try checkHealth()
        XCTAssertEqual(try healthRows("message",task:t).count,1)
        try router.closeStore(); router = try TestStore.router(root:directory.appendingPathComponent("store"))
        try checkHealth()
        let second = try health(p,t)
        XCTAssertEqual(first["request_id"] as? String,second["request_id"] as? String)
        XCTAssertEqual(first["deadline"] as? String,second["deadline"] as? String)
        XCTAssertEqual(try healthRows("message",task:t).count,1)
    }
    func testWorkHealthUnchangedOpenRequestDoesNotRewriteRecords() throws {
        let p = try project(), t = try ready(p), worker = try native(p,"health-unchanged-request",domain:"health-unchanged-request")
        let attempt = try claim(p,t,caller:worker), firstCheck = Date()
        try ageHealthAttempt(attempt,by:1300)
        try checkHealth(at:firstCheck)
        let messageID = try XCTUnwrap(health(p,t)["request_id"] as? String)
        func requestBytes() throws -> Data {
            try router.dbQueue.read { db in
                try XCTUnwrap(Data.fetchOne(db,sql:"SELECT CAST(data AS BLOB) FROM records WHERE id=?",arguments:[messageID]))
            }
        }
        let original = try requestBytes()
        let writes = LockedTestState<[String]>([])
        let immediateBegins = LockedTestState(0)
        try router.dbQueue.read { db in
            db.trace { event in
                guard case .statement(let statement) = event else { return }
                if statement.sql.hasPrefix("INSERT INTO records(") {
                    writes.withLock { $0.append(statement.sql) }
                } else if statement.sql.uppercased().hasPrefix("BEGIN IMMEDIATE") {
                    immediateBegins.withLock { $0 += 1 }
                }
            }
        }
        defer { try? router.dbQueue.read { $0.trace(options:[]) } }

        // The previous tick saved the still-open request even without a change.
        try healthWrite { db in
            var request = try router.record(db,messageID,type:"message")
            request["health_request"] = try XCTUnwrap(request["health_request"] as? JSON)
            try router.save(db,request,type:"message")
        }
        XCTAssertFalse(writes.snapshot.isEmpty)
        XCTAssertEqual(try requestBytes(),original)
        writes.withLock { $0 = [] }
        immediateBegins.withLock { $0 = 0 }
        for offset in [1.0, 600.0, 1199.0] {
            let result = try router.runWorkHealthChecks(at:firstCheck.addingTimeInterval(offset))
            XCTAssertEqual(result["inspected"] as? Int,1)
            XCTAssertEqual(result["changed"] as? Int,0)
            XCTAssertEqual(try requestBytes(),original)
        }
        XCTAssertTrue(writes.snapshot.isEmpty,"Waiting checks leave the main record store unwritten")
        XCTAssertEqual(immediateBegins.snapshot,0,"A quiet health check should not reserve the main write lock")

        try checkHealth(at:firstCheck.addingTimeInterval(1202))
        XCTAssertEqual(try health(p,t)["state"] as? String,"no_response")
        XCTAssertEqual(try requestBytes(),original,"The deadline notice leaves the request open for a late reply")
        writes.withLock { $0 = [] }
        try checkHealth(at:firstCheck.addingTimeInterval(1300))
        XCTAssertTrue(writes.snapshot.isEmpty,"Repeated no-response checks leave the main record store unwritten")

        let reply = try respondHealth(p,t,request:messageID,caller:worker)
        XCTAssertEqual(reply["outcome"] as? String,"resumed")
        XCTAssertNotEqual(try requestBytes(),original,"The actual outcome still updates the correlated request")
    }

    func testWorkHealthDefersWhenPinnedSnapshotGoesStaleBeforeFirstWrite() throws {
        let project = try self.project(), task = try ready(project)
        let handler = try native(project,"health-external-progress",domain:"health-external-progress")
        let attempt = try claim(project,task,caller:handler)
        let attemptID = try XCTUnwrap(attempt["id"] as? String)
        let checkDate = Date()
        let progressStamp = healthStamp(checkDate)
        try setAttemptClock(attempt,checkDate.addingTimeInterval(-1_500))
        var configuration = Configuration()
        configuration.prepareDatabase { db in
            try SchemaMigrations.installStorageCollation(db)
            CommandRouter.installTicketSearchFunctions(db)
        }
        let external = try DatabaseQueue(path:router.root.appendingPathComponent("checklist.sqlite").path,
                                         configuration:configuration)
        defer { try? external.close() }

        let originalStatement = router.fixtureStoreStatement
        var externalCommitted = false
        router.fixtureStoreStatement = { db, sql, arguments in
            if !externalCommitted, sql.hasPrefix("INSERT INTO records(") {
                // The writer has pinned and checked its snapshot. Commit new
                // progress immediately before it tries to save the stale note.
                try external.write { externalDB in
                    try externalDB.execute(sql:"UPDATE records SET data=json_set(data,'$.health_progress_at',?) WHERE id=?",
                                           arguments:[progressStamp,attemptID])
                    XCTAssertEqual(externalDB.changesCount,1)
                }
                externalCommitted = true
            }
            if let originalStatement { try originalStatement(db,sql,arguments) }
            else { try db.cachedStatement(sql:sql).execute(arguments:arguments) }
        }
        defer { router.fixtureStoreStatement = originalStatement }

        let stale = try router.runWorkHealthChecks(at:checkDate)
        XCTAssertTrue(externalCommitted)
        XCTAssertEqual(stale["deferred_count"] as? Int,1)
        XCTAssertTrue(try healthNotes(task).isEmpty)

        let fresh = try router.runWorkHealthChecks(at:checkDate)
        XCTAssertEqual(fresh["inspected"] as? Int,1)
        let view = try health(project,task)
        XCTAssertEqual(view["state"] as? String,"current")
        XCTAssertNil(view["request_id"])
        XCTAssertTrue(try healthNotes(task).isEmpty)
    }
    func testWorkHealthLivenessMetadataAndRepeatedCheckpointDoNotAdvanceProgress() throws {
        let p = try project(), t = try ready(p), w = try native(p,"health-live",domain:"health-L"), a = try claim(p,t,caller:w)
        var checkpoint = auth(p,a); checkpoint["progress"] = "Working on the parser"
        _ = try call("work_checkpoint",checkpoint,w)
        let old = ISO8601DateFormatter().string(from:Date().addingTimeInterval(-1300))
        try healthWrite { db in
            var row = try router.record(db,a["id"] as! String,type:"attempt"); row["health_progress_at"] = old; try router.save(db,row,type:"attempt")
        }
        _ = try call("work_checkpoint",checkpoint,w)
        let session = try router.dbQueue.read {try router.record($0,w.sessionID!,type:"session")}
        _ = try call("session_update",["project_id":p["id"]!,"expected_revision":session["revision"]!,"state":"connected"],w)
        let latest = try healthTask(p,t)
        _ = try call("task_edit",["project_id":p["id"]!,"task_id":t["id"]!,"expected_revision":latest["revision"]!,"patch":["title":"Cosmetic edit"]])
        _ = try call("task_get",["project_id":p["id"]!,"task_id":t["id"]!])
        try checkHealth()
        XCTAssertEqual(try health(p,t)["last_progress_at"] as? String,old)
        XCTAssertEqual(try health(p,t)["state"] as? String,"awaiting_response")
        XCTAssertNotNil(try health(p,t)["last_seen"] as? String)
        checkpoint["progress"] = "Working on the parser \n"
        _ = try call("work_checkpoint",checkpoint,w);try checkHealth()
        XCTAssertEqual(try health(p,t)["state"] as? String,"awaiting_response","Whitespace-only checkpoint changes do not answer the request")
        XCTAssertEqual(try health(p,t)["last_progress_at"] as? String,old)
    }
    func testWorkHealthAcceptedChildProgressAndUnacceptedOfferAreDistinct() throws {
        let p = try project(), t = try ready(p), parent = try native(p,"health-parent",domain:"health-P"), child = try native(p,"health-child",domain:"health-C")
        let a = try claim(p,t,caller:parent); try ageHealthAttempt(a)
        var input = auth(p,a); input["child_session_id"] = child.sessionID!; input["brief"] = "Bounded child work"; input["file_scopes"] = []; input["lane_scopes"] = []
        let offer = try call("work_delegate",input,parent)
        try checkHealth(); XCTAssertEqual(try health(p,t)["state"] as? String,"awaiting_response")
        let b = try call("work_child_accept",["project_id":p["id"]!,"delegation_id":offer["id"]!],child)
        var checkpoint = auth(p,b); checkpoint["progress"] = "Child parser verified"
        _ = try call("work_checkpoint",checkpoint,child)
        // The accepted-tree token distinguishes substantive progress even in the same second.
        try checkHealth(); XCTAssertEqual(try health(p,t)["state"] as? String,"current")
        XCTAssertNil(try health(p,t)["request_id"])
    }
    func testWorkHealthRequestIsOneRelayCandidateAndItsReplyStartsNoTurn() throws {
        let p = try project(), t = try ready(p), w = try native(p,"health-relay",domain:"health-relay"), a = try claim(p,t,caller:w)
        let bridge = Caller(role:"owner",installation:"native-bridge",projectIDs:[])
        func candidates() throws -> [JSON] {
            // The service applies NativeRelayOrigin.forDispatch to these: a system message relays only with its marker.
            (try call("delivery_pending",["native_session_ids":[w.sessionID!],"native_dispatch_candidates":true],bridge)["deliveries"] as! [JSON])
                .filter { ($0["message"] as? JSON)?["origin"] as? String != "system" || $0["native_relay"] != nil }
        }
        try ageHealthAttempt(a); try checkHealth()
        let first = try XCTUnwrap(try candidates().first)
        XCTAssertEqual(try candidates().count,1)
        XCTAssertEqual(first["native_relay"] as? String,"work_health")
        XCTAssertEqual((first["message"] as? JSON)?["origin"] as? String,"system")
        _ = try call("delivery_record",["delivery_id":first["id"]!,"state":"transport_written","receipt":["bytes":1]],bridge)
        try checkHealth()
        XCTAssertTrue(try candidates().isEmpty,"A repeated tick keeps one request and one relay write")
        let mid = try health(p,t)["request_id"] as! String
        try checkHealth(at:Date().addingTimeInterval(1202))
        XCTAssertTrue(try candidates().isEmpty,"The no-response notice stays on pickup")
        XCTAssertEqual(try respondHealth(p,t,request:mid,caller:w)["outcome"] as? String,"resumed")
        XCTAssertTrue(try candidates().isEmpty,"A reply starts no further turn for its author")
        try checkHealth(at:Date().addingTimeInterval(4000))
        XCTAssertNotEqual(try health(p,t)["request_id"] as? String,mid,"A later request exists")
        XCTAssertTrue(try candidates().isEmpty,"A later request with no new progress stays on pickup")
    }
    private func healthRelays(_ w: Caller) throws -> [JSON] {
        let bridge = Caller(role:"owner",installation:"native-bridge",projectIDs:[])
        return try (call("delivery_pending",["native_session_ids":[w.sessionID!],"native_dispatch_candidates":true],bridge)["deliveries"] as! [JSON]).filter { $0["native_relay"] != nil }
    }
    private func healthCheckpoint(_ p: JSON, _ t: JSON, _ a: JSON, _ w: Caller, wait: String? = nil, step: Int = 0) throws {
        var input = auth(p,a); input["progress"] = "Substantive step \(step)"; input["direction_cursor"] = try call("task_context",["project_id":p["id"]!,"task_id":t["id"]!],w)["direction_cursor"]
        if let wait { input["waiting_for_resource"] = wait }
        _ = try call("work_checkpoint",input,w)
    }
    func testWorkHealthKnownWaitStopsTheRelayAndStaysVisible() throws {
        let p = try project(), t = try ready(p), w = try native(p,"health-wait",domain:"health-wait"), a = try claim(p,t,caller:w)
        try healthCheckpoint(p,t,a,w,wait:"runner session")
        try checkHealth(at:Date().addingTimeInterval(1300))
        let state = try health(p,t)
        XCTAssertNotNil(state["request_id"],"The request stays available on pickup")
        XCTAssertTrue(try healthRelays(w).isEmpty)
        XCTAssertEqual((state["known_waits"] as? [JSON])?.first?["reason"] as? String,"runner session")
    }
    func testWorkHealthRelaysAtMostThreeTimesPerAttemptAcrossNewProgress() throws {
        let p = try project(), t = try ready(p), w = try native(p,"health-cap",domain:"health-cap"), a = try claim(p,t,caller:w)
        let bridge = Caller(role:"owner",installation:"native-bridge",projectIDs:[])
        var relays = 0
        for cycle in 1...5 {
            try healthCheckpoint(p,t,a,w,step:cycle)
            let date = Date().addingTimeInterval(Double(cycle) * 4000)
            try checkHealth(at:date); try checkHealth(at:date.addingTimeInterval(1300))
            for delivery in try healthRelays(w) {
                relays += 1
                _ = try call("delivery_record",["delivery_id":delivery["id"]!,"state":"transport_written","receipt":["bytes":1]],bridge)
            }
        }
        XCTAssertEqual(relays,3)
    }
    func testWorkHealthRespondNamesAWaitThatStopsTheRelayUntilProgress() throws {
        let p = try project(), t = try ready(p), w = try native(p,"health-named",domain:"health-named"), a = try claim(p,t,caller:w)
        let bridge = Caller(role:"owner",installation:"native-bridge",projectIDs:[])
        try ageHealthAttempt(a); try checkHealth()
        let first = try XCTUnwrap(try healthRelays(w).first)
        _ = try call("delivery_record",["delivery_id":first["id"]!,"state":"transport_written","receipt":["bytes":1]],bridge)
        let mid = try health(p,t)["request_id"] as! String
        XCTAssertEqual(try call("work_health_respond",["project_id":p["id"]!,"task_id":t["id"]!,"request_id":mid,"expected_revision":healthTask(p,t)["revision"]!,"progress":"Waiting","known_wait":"runner session"],w)["outcome"] as? String,"resumed")
        let waits = try health(p,t)["known_waits"] as? [JSON]
        XCTAssertEqual(waits?.first?["kind"] as? String,"reported");XCTAssertEqual(waits?.first?["reason"] as? String,"runner session")
        try healthCheckpoint(p,t,a,w,step:1)
        try checkHealth(at:Date().addingTimeInterval(4000))
        XCTAssertTrue((try health(p,t)["known_waits"] as? [JSON] ?? []).isEmpty,"New progress clears a named wait")
    }
    func testWorkHealthDependencyWaitStopsTheRelay() throws {
        let p = try project(), t = try ready(p), prerequisite = try ready(p), w = try native(p,"health-dep",domain:"health-dep"), a = try claim(p,t,caller:w)
        try healthWrite { db in
            try router.save(db,["id":uuid(),"project_id":p["id"]!,"source_task_id":t["id"]!,"target_task_id":prerequisite["id"]!,"relation":"depends_on","required":true,"state":"active","revision":1],type:"relation")
        }
        try ageHealthAttempt(a); try checkHealth()
        let state = try health(p,t)
        XCTAssertNotNil(state["request_id"]);XCTAssertTrue((state["known_waits"] as? [JSON] ?? []).contains { $0["kind"] as? String == "dependency" })
        XCTAssertTrue(try healthRelays(w).isEmpty)
    }
    func testWorkHealthPreparedRelayUsesCurrentPrerequisitesAndMatchesLegacyDecision() throws {
        let p = try project(), prerequisite = try ready(p)
        for required in [false,true] {
            let t = try ready(p), session = "health-dependency-race-\(required)"
            let worker = try native(p,session,domain:session)
            let attempt = try claim(p,t,caller:worker)
            try ageHealthAttempt(attempt,by:1300)
            XCTAssertTrue((try health(p,t)["known_waits"] as? [JSON] ?? []).isEmpty)
            let legacyAllowsRelay = LockedTestState<Bool?>(nil)
            router.workHealthPreparationProbe = { [self] in
                try healthWrite { db in
                    try router.save(db,["id":uuid(),"project_id":p["id"]!,"source_task_id":t["id"]!,"target_task_id":prerequisite["id"]!,"relation":"depends_on","required":required,"state":"active","revision":1],type:"relation")
                    let task = try router.record(db,t["id"] as! String,type:"task")
                    let selected = try router.selectedTaskHealthFacts(db,task:task)
                    let blockers = try XCTUnwrap(selected["prerequisite_blockers"] as? [JSON])
                    legacyAllowsRelay.withLock { $0 = blockers.isEmpty }
                }
            }
            defer { router.workHealthPreparationProbe = nil }
            try checkHealth()
            let state = try health(p,t)
            XCTAssertNotNil(state["request_id"],"The note remains available on pickup")
            XCTAssertEqual(legacyAllowsRelay.snapshot,!required)
            XCTAssertEqual(!((try healthRelays(worker)).isEmpty),legacyAllowsRelay.snapshot)
        }
    }
    func testWorkHealthRelaysOncePerSessionAcrossTicketsInItsInterval() throws {
        let p = try project(), w = try native(p,"health-many",domain:"health-many")
        let first = try ready(p), second = try ready(p), a = try claim(p,first,caller:w), b = try claim(p,second,caller:w)
        try ageHealthAttempt(a); try ageHealthAttempt(b); try checkHealth()
        XCTAssertNotNil(try health(p,first)["request_id"]); XCTAssertNotNil(try health(p,second)["request_id"])
        let only = try XCTUnwrap(try healthRelays(w).first)
        XCTAssertEqual(try healthRelays(w).count,1)
        let bridge = Caller(role:"owner",installation:"native-bridge",projectIDs:[])
        _ = try call("delivery_record",["delivery_id":only["id"]!,"state":"transport_written","receipt":["bytes":1]],bridge)
        let refused = (only["message"] as? JSON)?["task_id"] as? String == first["id"] as? String ? second : first
        XCTAssertNil(try healthTask(p,refused)["work_health"].flatMap { ($0 as? JSON)?["relay_count"] },"A refused relay spends no count")
    }
    func testWorkHealthLateReplyResumesCurrentHandlerAndIsIdempotent() throws {
        let p = try project(), t = try ready(p), w = try native(p,"health-late",domain:"health-Late"), a = try claim(p,t,caller:w)
        try ageHealthAttempt(a); try checkHealth()
        let mid = try health(p,t)["request_id"] as! String
        try checkHealth(at:Date().addingTimeInterval(1202))
        XCTAssertEqual(try respondHealth(p,t,request:mid,caller:w)["outcome"] as? String,"resumed")
        let notes = try healthRows("message",task:t).count
        XCTAssertEqual(try respondHealth(p,t,request:mid,caller:w)["outcome"] as? String,"resumed")
        XCTAssertEqual(try healthRows("message",task:t).filter { $0["kind"] as? String == "work_health" }.count,3)
        XCTAssertEqual(try healthRows("message",task:t).count,notes+1,"A new explicit response retains its own history, never repeats the outcome notice")
        XCTAssertEqual(try healthTask(p,t)["active_attempt_id"] as? String,a["id"] as? String)
        XCTAssertEqual(try health(p,t)["response_without_new_progress"] as? Bool,true)
    }
    func testWorkHealthLateReplyAfterTakeoverPreservesNewClaimAndAssignment() throws {
        let p = try project(), t = try ready(p), first = try native(p,"health-old",domain:"health-old"), next = try native(p,"health-new",domain:"health-new")
        let a = try claim(p,t,caller:first); try ageHealthAttempt(a); try checkHealth()
        let mid = try XCTUnwrap(health(p,t)["request_id"] as? String), current = try healthTask(p,t)
        let replacement = try call("work_takeover",["project_id":p["id"]!,"task_id":t["id"]!,"expected_revision":current["revision"]!,"reason":"Explicit takeover for this fixture"],next)
        let before = try healthTask(p,t)
        XCTAssertEqual(try respondHealth(p,t,request:mid,caller:first)["outcome"] as? String,"fresh_claim_or_handoff_required")
        let after = try healthTask(p,t)
        XCTAssertEqual(after["active_attempt_id"] as? String,replacement["id"] as? String)
        XCTAssertEqual(before["revision"] as? Int,after["revision"] as? Int)
    }
    func testWorkHealthOrdinaryCorrelatedReplyUsesTheSameReconciliation() throws {
        let p = try project(), t = try ready(p), w = try native(p,"health-reply",domain:"health-reply"), a = try claim(p,t,caller:w)
        try ageHealthAttempt(a); try checkHealth()
        let mid = try health(p,t)["request_id"] as! String
        let result = try call("message_send",["project_id":p["id"]!,"task_id":t["id"]!,"reply_to":mid,"body":"Still handling; the build is finite and running"],w)
        XCTAssertEqual((result["health_reconciliation"] as? JSON)?["outcome"] as? String,"resumed")
        XCTAssertEqual(try health(p,t)["state"] as? String,"current")
    }
    func testWorkHealthPauseResumeAndBackwardClockRebaseWithoutDuplicatePing() throws {
        let p = try project(), t = try ready(p), w = try native(p,"health-pause",domain:"health-pause"), a = try claim(p,t,caller:w)
        try ageHealthAttempt(a); try checkHealth()
        let mid = try health(p,t)["request_id"] as! String
        let paused = try call("project_settings_save",["project_id":p["id"]!,"expected_revision":p["revision"]!,"work_health_settings":["enabled":false,"inactivity_minutes":15,"response_grace_minutes":15]])
        try checkHealth(at:Date().addingTimeInterval(86400)); XCTAssertEqual(try health(p,t)["state"] as? String,"paused")
        _ = try call("project_settings_save",["project_id":p["id"]!,"expected_revision":paused["revision"]!,"work_health_settings":["enabled":true,"inactivity_minutes":15,"response_grace_minutes":15]])
        try checkHealth(); XCTAssertEqual(try health(p,t)["state"] as? String,"awaiting_response")
        try checkHealth(at:Date().addingTimeInterval(-100)); XCTAssertEqual(try health(p,t)["state"] as? String,"awaiting_response")
        XCTAssertEqual(try health(p,t)["request_id"] as? String,mid)
        XCTAssertEqual(try healthRows("message",task:t).count,1)
    }
    func testWorkHealthKnownWaitsRemainVisibleAndNeverProveProgress() throws {
        let p = try project(), t = try ready(p), w = try native(p,"health-wait",domain:"health-wait"), a = try claim(p,t,caller:w)
        var input = auth(p,a);input["progress"] = "Waiting for build";input["waiting_for_resource"] = "Build queue"
        _ = try call("work_checkpoint",input,w)
        _ = try call("human_request_create",["project_id":p["id"]!,"task_id":t["id"]!,"title":"Choose a fixture option","blocking":true,"questions":[["id":"q","prompt":"Which option?"]]],w)
        let waits = try health(p,t)["known_waits"] as! [JSON]
        XCTAssertTrue(waits.contains { $0["kind"] as? String == "human" })
        XCTAssertTrue(waits.contains { $0["reason"] as? String == "Build queue" })
        try checkHealth(at:Date().addingTimeInterval(1300))
        XCTAssertEqual(try health(p,t)["state"] as? String,"awaiting_response")
    }
    func testWorkHealthEndedSessionRetainsClaimAndHonestPickupFallback() throws {
        let p = try project(), t = try ready(p), w = try native(p,"health-ended",domain:"health-ended"), a = try claim(p,t,caller:w)
        let session = try router.dbQueue.read {try router.record($0,w.sessionID!,type:"session")}
        _ = try call("session_update",["project_id":p["id"]!,"session_id":w.sessionID!,"expected_revision":session["revision"]!,"state":"ended"])
        try ageHealthAttempt(a);try checkHealth()
        let state = try health(p,t)
        XCTAssertEqual(state["delivery_state"] as? String,"saved_for_pickup")
        XCTAssertEqual(state["session_state"] as? String,"ended")
        XCTAssertEqual(try healthTask(p,t)["active_attempt_id"] as? String,a["id"] as? String)
        XCTAssertTrue((state["native_wake"] as? String ?? "").contains("otherwise MCP pickup"))
    }
    func testWorkHealthMCPDiscoveryAndSelectedNativeProjection() throws {
        let p = try project(), t = try ready(p), w = try native(p,"health-catalog",domain:"health-catalog")
        let catalog = try call("tool_catalog",[:],w)["tools"] as! [JSON]
        XCTAssertTrue(catalog.contains { $0["name"] as? String == "work_health_get" })
        XCTAssertTrue(catalog.contains { $0["name"] as? String == "work_health_respond" })
        let ui = try call("task_context",["project_id":p["id"]!,"task_id":t["id"]!,"detail_level":"ui"])
        XCTAssertNotNil((ui["task"] as? JSON)?["work_health"] as? JSON)
    }

    func testWorkHealthTriageOrchestratorFallbackKeepsMembershipAndNotifiesOnce() throws {
        let p = try project(), t = try ready(p), sibling = try ready(p), worker = try native(p,"health-orchestrator",domain:"health-orchestrator")
        var group = try call("triage_create",["project_id":p["id"]!,"name":"Health phase","phase":"implementation"])
        for task in [t,sibling] { group = try call("group_membership",["project_id":p["id"]!,"group_id":group["id"]!,"expected_revision":group["revision"]!,"task_id":task["id"]!,"action":"add"]) }
        group = try call("triage_orchestrate",["project_id":p["id"]!,"triage_id":group["id"]!,"expected_revision":group["revision"]!,"action":"start","progress":"Coordinating this implementation phase"],worker)
        try setHealthStatus(t,"review")
        let membership = try jsonString(group["members"]!)
        try checkHealth(at:Date().addingTimeInterval(1202))
        let view = try health(p,t), mid = try XCTUnwrap(view["request_id"] as? String)
        XCTAssertEqual((view["current_target"] as? JSON)?["kind"] as? String,"orchestration")
        XCTAssertEqual((view["deliveries"] as? [JSON])?.first?["recipient_session_id"] as? String,worker.sessionID)
        XCTAssertNil(try healthTask(p,t)["active_attempt_id"])
        try checkHealth(at:Date().addingTimeInterval(2405))
        let quiet = try call("workspace_page",["project_id":p["id"]!,"surface":"needs_quiet"])["rows"] as! [JSON]
        XCTAssertTrue(quiet.contains {$0["id"] as? String == t["id"] as? String},"Unclaimed Triage members surface unanswered health attention")
        _ = try respondHealth(p,t,request:mid,caller:worker)
        let after = try router.dbQueue.read {try router.record($0,group["id"] as! String,type:"group")}
        XCTAssertEqual(try jsonString(after["members"]!),membership)
        XCTAssertEqual(after["revision"] as? Int,group["revision"] as? Int)
        XCTAssertEqual(try healthTask(p,t)["status_category"] as? String,"review")
    }
    func testWorkHealthMaterialRevisionChangeRequiresFreshReconciliation() throws {
        let p = try project(), t = try ready(p), w = try native(p,"health-material",domain:"health-material"), a = try claim(p,t,caller:w)
        try ageHealthAttempt(a);try checkHealth()
        let mid = try health(p,t)["request_id"] as! String, current = try healthTask(p,t)
        _ = try call("task_edit",["project_id":p["id"]!,"task_id":t["id"]!,"expected_revision":current["revision"]!,"patch":["acceptance":["Changed requirement"]]])
        XCTAssertEqual(try respondHealth(p,t,request:mid,caller:w)["outcome"] as? String,"fresh_claim_or_handoff_required")
        XCTAssertEqual(try healthTask(p,t)["active_attempt_id"] as? String,a["id"] as? String)
    }
    func testWorkHealthWrongRecipientAndStaleRevisionCannotAnswer() throws {
        let p = try project(), t = try ready(p), w = try native(p,"health-exact",domain:"health-exact"), other = try native(p,"health-other",domain:"health-other"), a = try claim(p,t,caller:w)
        try ageHealthAttempt(a);try checkHealth()
        let mid = try health(p,t)["request_id"] as! String
        assertCode("FORBIDDEN") { _ = try self.respondHealth(p,t,request:mid,caller:other) }
        assertCode("REVISION_CONFLICT") { _ = try self.call("work_health_respond",["project_id":p["id"]!,"task_id":t["id"]!,"request_id":mid,"expected_revision":1,"progress":"Still working"],w) }
        XCTAssertEqual(try health(p,t)["state"] as? String,"awaiting_response")
    }

    func testWorkHealthFifteenMinuteOverrideAndSevenMinuteGraceBoundaries() throws {
        let p = try project(), t = try ready(p), w = try native(p,"health-boundary",domain:"health-boundary")
        _ = try call("project_settings_save",["project_id":p["id"]!,"expected_revision":p["revision"]!,"work_health_settings":["enabled":true,"inactivity_minutes":15,"response_grace_minutes":7]])
        let attempt = try claim(p,t,caller:w)
        // Bind the synthetic claim and observation to one exact whole-second
        // clock; host load between a real claim and Date() cannot move a boundary.
        let start = Date(timeIntervalSince1970:floor(Date().timeIntervalSince1970))
        try healthWrite { db in var row=try router.record(db,attempt["id"] as! String,type:"attempt");row["started_at"]=ISO8601DateFormatter().string(from:start);try router.save(db,row,type:"attempt") }
        try checkHealth(at:start.addingTimeInterval(899));XCTAssertEqual(try health(p,t)["state"] as? String,"current")
        try checkHealth(at:start.addingTimeInterval(901));XCTAssertEqual(try health(p,t)["state"] as? String,"awaiting_response")
        try checkHealth(at:start.addingTimeInterval(1320));XCTAssertEqual(try health(p,t)["state"] as? String,"awaiting_response")
        try checkHealth(at:start.addingTimeInterval(1322));XCTAssertEqual(try health(p,t)["state"] as? String,"no_response")
    }
    func testWorkHealthLargeProjectDecodesOnlyCandidatePage() throws {
        try QualificationSuite.requireEnabled()
        let p = try project(), t = try ready(p), w = try native(p,"health-large",domain:"health-large"), a = try claim(p,t,caller:w)
        try healthWrite { db in
            for index in 0..<20000 {
                var row=t;row["id"]="health-inactive-" + String(index);row["key"]="E-" + String(index + 100);try router.save(db,row,type:"task")
            }
        }
        let start=Date(), result=try router.runWorkHealthChecks()
        print("CL-129 owned 20,001-task candidate page: \(Date().timeIntervalSince(start)) seconds; decoded \(result["scanned"]!)")
        XCTAssertEqual(result["scanned"] as? Int,1)
        XCTAssertEqual(result["inspected"] as? Int,1)
        XCTAssertEqual(try healthTask(p,t)["active_attempt_id"] as? String,a["id"] as? String)
    }

    func testWorkHealthNoResponseAndLateOutcomeNotifyWaitingCoordinatorOnce() throws {
        let p = try project(), t = try ready(p), sibling = try ready(p), handler = try native(p,"health-notice-handler",domain:"health-notice-handler"), coordinator = try native(p,"health-notice-coordinator",domain:"health-notice-coordinator")
        let attempt = try claim(p,t,caller:handler)
        var group = try call("triage_create",["project_id":p["id"]!,"name":"Waiting coordinator","phase":"implementation"])
        for task in [t,sibling] { group = try call("group_membership",["project_id":p["id"]!,"group_id":group["id"]!,"expected_revision":group["revision"]!,"task_id":task["id"]!,"action":"add"]) }
        _ = try call("triage_orchestrate",["project_id":p["id"]!,"triage_id":group["id"]!,"expected_revision":group["revision"]!,"action":"start"],coordinator)
        try ageHealthAttempt(attempt);try checkHealth()
        let mid=try health(p,t)["request_id"] as! String
        try checkHealth(at:Date().addingTimeInterval(1202))
        let note=try health(p,t)["no_response_note_id"] as! String
        let inbox=try call("session_inbox",["project_id":p["id"]!],coordinator)["deliveries"] as! [JSON]
        XCTAssertEqual(inbox.filter {$0["message_id"] as? String == note}.count,1)
        XCTAssertEqual(inbox.first {$0["message_id"] as? String == note}?["recipient_session_id"] as? String,coordinator.sessionID)
        _ = try respondHealth(p,t,request:mid,caller:handler)
        _ = try respondHealth(p,t,request:mid,caller:handler)
        let result=try router.dbQueue.read {try router.record($0,mid,type:"message")}["health_request"] as! JSON
        let outcome=result["outcome_note_id"] as! String
        let after=try call("session_inbox",["project_id":p["id"]!],coordinator)["deliveries"] as! [JSON]
        XCTAssertEqual(after.filter {$0["message_id"] as? String == outcome}.count,1)
        XCTAssertEqual(after.first {$0["message_id"] as? String == outcome}?["state"] as? String,"queued")
        let retained=try router.dbQueue.read {try router.record($0,group["id"] as! String,type:"group")}
        XCTAssertEqual((retained["members"] as? [JSON])?.count,2)
    }
    func testWorkHealthRevokedGenerationCannotResumeAndPolicyRevocationNeedsReconciliation() throws {
        let p = try project(), t = try ready(p), w = try native(p,"health-revoked",domain:"health-revoked"), a = try claim(p,t,caller:w)
        try ageHealthAttempt(a);try checkHealth()
        let mid=try health(p,t)["request_id"] as! String
        try healthWrite { db in var attempt=try router.record(db,a["id"] as! String,type:"attempt");attempt["policy_authority_revoked"]=true;try router.save(db,attempt,type:"attempt") }
        XCTAssertEqual(try respondHealth(p,t,request:mid,caller:w)["outcome"] as? String,"fresh_claim_or_handoff_required")
        let session=try router.dbQueue.read {try router.record($0,w.sessionID!,type:"session")}
        _ = try call("session_update",["project_id":p["id"]!,"session_id":w.sessionID!,"expected_revision":session["revision"]!,"state":"revoked"])
        assertCode("STALE_CLAIM") {_ = try self.respondHealth(p,t,request:mid,caller:w)}
        XCTAssertEqual(try healthTask(p,t)["active_attempt_id"] as? String,a["id"] as? String)
    }

    func testWorkHealthReviewAttemptUsesExactReviewHandlerAndPhase() throws {
        try sourceFixture()
        let p = try project(), t = try ready(p), author = try native(p,"health-review-author",domain:"health-review-author"), reviewer = try native(p,"health-reviewer",domain:"health-reviewer",provider:"claude")
        let attempt=try claim(p,t,caller:author)
        var input=auth(p,attempt);input["acceptance_revision"]=1;input["evidence_manifest"]=["kind":"source","source_capture":[:]]
        let submitted=try call("work_submit",input,author), review=try reviewClaim(p,submitted,reviewer)
        try ageHealthAttempt(review);try checkHealth()
        let state=try health(p,t)
        XCTAssertEqual((state["current_target"] as? JSON)?["phase"] as? String,"review")
        XCTAssertEqual((state["deliveries"] as? [JSON])?.first?["recipient_session_id"] as? String,reviewer.sessionID)
        XCTAssertEqual(try healthTask(p,t)["active_attempt_id"] as? String,review["id"] as? String)
    }

    func testWorkHealthReleasedWorkKeepsHistoryWithoutActiveAttention() throws {
        let p = try project(), t = try ready(p), w = try native(p,"health-release",domain:"health-release"), a = try claim(p,t,caller:w)
        try ageHealthAttempt(a);try checkHealth();try checkHealth(at:Date().addingTimeInterval(1202))
        var input=auth(p,a);input["reason"]="Explicit ordinary release after the fixture observation"
        _ = try call("work_release",input,w)
        XCTAssertEqual(try health(p,t)["state"] as? String,"inactive")
        XCTAssertEqual(try health(p,t)["attention"] as? Bool,false)
        let quiet = try call("workspace_page",["project_id":p["id"]!,"surface":"needs_quiet"])["rows"] as! [JSON]
        XCTAssertFalse(quiet.contains {$0["id"] as? String == t["id"] as? String})
        XCTAssertEqual(try healthRows("message",task:t).filter {$0["kind"] as? String == "work_health"}.count,2)
    }

    // CL-412: a ticket with no active attempt in an actively orchestrated Triage.
    private static let orchestratedProgress = "Coordinating this implementation phase"
    private func healthStamp(_ date: Date) -> String { ISO8601DateFormatter().string(from:date) }
    /// A ticket with no active attempt in another status: for example, submitted work that waits for a reviewer.
    private func setHealthStatus(_ t: JSON, _ category: String) throws {
        try healthWrite { db in
            var row = try router.record(db,t["id"] as! String,type:"task")
            row["status_id"] = try XCTUnwrap(try router.records(db,type:"status",project:t["project_id"] as? String).first {$0["category"] as? String == category})["id"]
            try router.save(db,row,type:"task")
        }
    }
    private func orchestratedHealthTriage(_ p: JSON, _ tasks: [JSON], _ orchestrator: Caller) throws -> JSON {
        var group = try call("triage_create",["project_id":p["id"]!,"name":"Health clock","phase":"implementation"])
        for task in tasks { group = try call("group_membership",["project_id":p["id"]!,"group_id":group["id"]!,"expected_revision":group["revision"]!,"task_id":task["id"]!,"action":"add"]) }
        return try call("triage_orchestrate",["project_id":p["id"]!,"triage_id":group["id"]!,"expected_revision":group["revision"]!,"action":"start","progress":Self.orchestratedProgress],orchestrator)
    }
    private func setTriageClock(_ group: JSON, _ date: Date) throws {
        try healthWrite { db in
            var row = try router.record(db,group["id"] as! String,type:"group"), o = row["orchestration"] as! JSON
            o["health_progress_at"] = healthStamp(date); o["started_at"] = healthStamp(date); row["orchestration"] = o
            try router.save(db,row,type:"group")
        }
    }
    private func setAttemptClock(_ a: JSON, _ date: Date) throws {
        try healthWrite { db in
            var row = try router.record(db,a["id"] as! String,type:"attempt")
            row["started_at"] = healthStamp(date); row["health_progress_at"] = healthStamp(date)
            try router.save(db,row,type:"attempt")
        }
    }
    private func releaseHealthAttempt(_ p: JSON, _ a: JSON, _ w: Caller) throws {
        var input = auth(p,a); input["reason"] = "Released for the fixture observation"
        _ = try call("work_release",input,w)
    }
    private func triageCheckpoint(_ p: JSON, _ group: JSON, _ o: Caller, progress: String) throws {
        let current = try router.dbQueue.read {try router.record($0,group["id"] as! String,type:"group")}
        _ = try call("triage_orchestrate",["project_id":p["id"]!,"triage_id":group["id"]!,"expected_revision":current["revision"]!,"action":"checkpoint","progress":progress],o)
    }

    func testWorkHealthUnclaimedMemberReadsNewestOfTriageCheckpointAndOwnAttempts() throws {
        let p = try project(), t = try ready(p), now = Date()
        let o = try native(p,"clock-orchestrator",domain:"clock-o"), w = try native(p,"clock-worker",domain:"clock-w")
        let group = try orchestratedHealthTriage(p,[t],o), a = try claim(p,t,caller:w)
        try healthCheckpoint(p,t,a,w,step:1)
        let ticketTime = now.addingTimeInterval(-3000), oldTriage = now.addingTimeInterval(-6000)
        try setAttemptClock(a,ticketTime)
        try healthCheckpoint(p,t,a,w,step:1)
        try releaseHealthAttempt(p,a,w)
        try setTriageClock(group,oldTriage)
        XCTAssertNil(try healthTask(p,t)["active_attempt_id"])
        var view = try health(p,t)
        XCTAssertEqual((view["current_target"] as? JSON)?["kind"] as? String,"orchestration")
        XCTAssertEqual(view["last_progress_at"] as? String,healthStamp(ticketTime),"A released attempt and not the older Triage checkpoint; a repeated checkpoint does not advance it")
        XCTAssertEqual(view["last_progress_clock"] as? String,"ticket_attempt")
        // A read and a heartbeat do not advance it. Neither does a repeated Triage checkpoint.
        let session = try router.dbQueue.read {try router.record($0,o.sessionID!,type:"session")}
        _ = try call("session_update",["project_id":p["id"]!,"expected_revision":session["revision"]!,"state":"connected"],o)
        _ = try healthTask(p,t)
        try triageCheckpoint(p,group,o,progress:Self.orchestratedProgress)
        view = try health(p,t)
        XCTAssertEqual(view["last_progress_at"] as? String,healthStamp(ticketTime))
        // A newer Triage checkpoint is the newest clock.
        let newTriage = now.addingTimeInterval(-1000)
        try setTriageClock(group,newTriage)
        view = try health(p,t)
        XCTAssertEqual(view["last_progress_at"] as? String,healthStamp(newTriage))
        XCTAssertEqual(view["last_progress_clock"] as? String,"triage_checkpoint")
    }

    func testWorkHealthMalformedAttemptRecordCannotRollBackTheHealthPage() throws {
        let p = try project(), t = try ready(p)
        let o = try native(p,"malformed-orchestrator",domain:"malformed-o"), w = try native(p,"malformed-worker",domain:"malformed-w")
        let group = try orchestratedHealthTriage(p,[t],o), a = try claim(p,t,caller:w)
        try healthCheckpoint(p,t,a,w,step:1)
        try releaseHealthAttempt(p,a,w)
        try setTriageClock(group,Date().addingTimeInterval(-6000))
        try router.dbQueue.write { db in
            try db.execute(sql:"INSERT INTO records(id,project_id,type,revision,data) VALUES ('malformed-attempt',?,'attempt',1,'{not json')",arguments:[p["id"] as! String])
        }
        let view = try health(p,t)
        XCTAssertEqual((view["current_target"] as? JSON)?["kind"] as? String,"orchestration")
        XCTAssertEqual(view["last_progress_clock"] as? String,"ticket_attempt")
        XCTAssertNoThrow(try checkHealth())
    }

    func testWorkHealthSubmissionIsProgressOfTheTicket() throws {
        try sourceFixture()
        let p = try project(), t = try ready(p), now = Date()
        let o = try native(p,"submit-orchestrator",domain:"submit-o")
        let group = try orchestratedHealthTriage(p,[t],o), a = try claim(p,t)
        try setAttemptClock(a,now.addingTimeInterval(-3000)); try setTriageClock(group,now.addingTimeInterval(-6000))
        _ = try submitSource(p,a)
        let view = try health(p,t), read = try XCTUnwrap(view["last_progress_at"] as? String)
        XCTAssertGreaterThan(try XCTUnwrap(ISO8601DateFormatter().date(from:read)),now.addingTimeInterval(-60))
        XCTAssertEqual(view["last_progress_clock"] as? String,"ticket_attempt")
    }

    func testWorkHealthNoteStatesTheClockItRead() throws {
        let p = try project(), own = try ready(p), quiet = try ready(p), active = try ready(p), now = Date()
        let o = try native(p,"note-orchestrator",domain:"note-o"), w = try native(p,"note-worker",domain:"note-w")
        let group = try orchestratedHealthTriage(p,[own,quiet],o), a = try claim(p,own,caller:w)
        try releaseHealthAttempt(p,a,w)
        try setAttemptClock(a,now.addingTimeInterval(-3000)); try setTriageClock(group,now.addingTimeInterval(-6000))
        try setHealthStatus(own,"review"); try setHealthStatus(quiet,"review")
        let b = try claim(p,active,caller:w)
        try ageHealthAttempt(b,by:3000)
        try checkHealth(at:now)
        func request(_ task: JSON) throws -> JSON { try XCTUnwrap(healthRows("message",task:task).first {$0["kind"] as? String == "work_health"}) }
        XCTAssertTrue(try XCTUnwrap(request(own)["body"] as? String).contains(healthStamp(now.addingTimeInterval(-3000)) + " (the ticket's own attempt)."))
        XCTAssertTrue(try XCTUnwrap(request(quiet)["body"] as? String).contains(healthStamp(now.addingTimeInterval(-6000)) + " (the Triage checkpoint)."))
        XCTAssertTrue(try XCTUnwrap(request(active)["body"] as? String).contains("(the ticket's own attempt)."))
        XCTAssertEqual((try request(own)["health_request"] as? JSON)?["progress_clock"] as? String,"ticket_attempt")
        XCTAssertEqual((try request(quiet)["health_request"] as? JSON)?["progress_clock"] as? String,"triage_checkpoint")
    }

    func testWorkHealthTicketProgressAnswersThePendingCheckAndStartsNoNewRelay() throws {
        let p = try project(), t = try ready(p), now = Date(), bridge = Caller(role:"owner",installation:"native-bridge",projectIDs:[])
        let o = try native(p,"relay-orchestrator",domain:"relay-o"), w = try native(p,"relay-worker",domain:"relay-w")
        let group = try orchestratedHealthTriage(p,[t],o)
        let a = try claim(p,healthTask(p,t),caller:w)
        try releaseHealthAttempt(p,a,w)
        try setAttemptClock(a,now.addingTimeInterval(-3500)); try setHealthStatus(t,"review")
        try setTriageClock(group,now.addingTimeInterval(-3000))
        try checkHealth(at:now.addingTimeInterval(-600))
        let first = try XCTUnwrap(try healthRelays(o).first,"The first request relays to the orchestrator")
        _ = try call("delivery_record",["delivery_id":first["id"]!,"state":"transport_written","receipt":["bytes":1]],bridge)
        let mid = try XCTUnwrap(try health(p,t)["request_id"] as? String)
        // An attempt older than the request does not answer it.
        try setAttemptClock(a,now.addingTimeInterval(-1000))
        try checkHealth(at:now.addingTimeInterval(-500))
        XCTAssertEqual(try health(p,t)["request_id"] as? String,mid)
        // Progress of the ticket after the request answers it.
        try setAttemptClock(a,now.addingTimeInterval(-100))
        try checkHealth(at:now)
        let answered = try router.dbQueue.read {try router.record($0,mid,type:"message")}["health_request"] as? JSON
        XCTAssertEqual(answered?["outcome"] as? String,"progress_observed")
        var view = try health(p,t)
        XCTAssertNil(view["request_id"]); XCTAssertEqual(view["state"] as? String,"current")
        // The next request is past the session interval and still does not relay: the token did not change.
        try checkHealth(at:now.addingTimeInterval(1400))
        view = try health(p,t)
        XCTAssertNotNil(view["request_id"]); XCTAssertNotEqual(view["request_id"] as? String,mid)
        XCTAssertTrue(try healthRelays(o).isEmpty,"Progress of the ticket starts no new relay")
        XCTAssertEqual(try healthTask(p,t)["work_health"].flatMap {($0 as? JSON)?["relay_count"] as? Int},1)
    }

    func testWorkHealthTicketProgressClearsAWaitNamedByTheOrchestrator() throws {
        let p = try project(), t = try ready(p), now = Date()
        let o = try native(p,"wait-orchestrator",domain:"wait-o"), w = try native(p,"wait-worker",domain:"wait-w")
        let group = try orchestratedHealthTriage(p,[t],o)
        let a = try claim(p,healthTask(p,t),caller:w)
        try releaseHealthAttempt(p,a,w)
        try setAttemptClock(a,now.addingTimeInterval(-3500)); try setHealthStatus(t,"review")
        try setTriageClock(group,now.addingTimeInterval(-3000))
        try checkHealth(at:now.addingTimeInterval(-600))
        let mid = try XCTUnwrap(try health(p,t)["request_id"] as? String)
        XCTAssertEqual(try call("work_health_respond",["project_id":p["id"]!,"task_id":t["id"]!,"request_id":mid,"expected_revision":healthTask(p,t)["revision"]!,"progress":"Waiting","known_wait":"runner session"],o)["outcome"] as? String,"resumed")
        try setAttemptClock(a,now.addingTimeInterval(-3000))
        try checkHealth(at:now.addingTimeInterval(5))
        XCTAssertEqual((try health(p,t)["known_waits"] as? [JSON])?.first?["kind"] as? String,"reported","An older attempt does not clear the wait")
        try setAttemptClock(a,now.addingTimeInterval(30))
        try checkHealth(at:now.addingTimeInterval(40))
        XCTAssertTrue((try health(p,t)["known_waits"] as? [JSON] ?? []).isEmpty,"Progress of the ticket clears a named wait")
    }

    // CL-414: a Queued ticket that no one holds has no work to check.
    private func healthNotes(_ t: JSON) throws -> [JSON] { try healthRows("message",task:t).filter {$0["kind"] as? String == "work_health"} }

    func testWorkHealthQueuedTicketWithNoAttemptGetsNoRequestAndNoRelay() throws {
        let p = try project(), t = try ready(p), now = Date()
        let o = try native(p,"queued-orchestrator",domain:"queued-o")
        let group = try orchestratedHealthTriage(p,[t],o)
        try setTriageClock(group,now.addingTimeInterval(-6000))
        // One tick past each interval, with a changed Triage checkpoint before the later ticks.
        for (index,seconds) in [0.0,1300,2600,10000].enumerated() {
            if index > 0 { try triageCheckpoint(p,group,o,progress:"Triage step \(index)") }
            try checkHealth(at:now.addingTimeInterval(seconds))
            XCTAssertTrue(try healthNotes(t).isEmpty,"No health note at tick \(index)")
            XCTAssertTrue(try healthRelays(o).isEmpty,"No relay at tick \(index)")
        }
        let view = try health(p,t)
        XCTAssertEqual(view["state"] as? String,"inactive"); XCTAssertEqual(view["attention"] as? Bool,false)
        XCTAssertNil(view["next_check_at"]); XCTAssertNil(view["request_id"])
        XCTAssertEqual((view["current_target"] as? JSON)?["kind"] as? String,"orchestration","The view still names the orchestrator")
        XCTAssertEqual(try healthTask(p,t)["status_category"] as? String,"queued")
        XCTAssertTrue((try router.dbQueue.read {try router.record($0,group["id"] as! String,type:"group")}["members"] as? [JSON] ?? []).count == 1,"Membership stays")
    }

    /// B2: a Codex app thread gets no queue relay, so the request stays on pickup, unchanged.
    func testWorkHealthRequestStaysInTheInboxWithItsPushState() throws {
        let p = try project(), t = try ready(p), w = try native(p,"health-inbox",domain:"health-inbox"), a = try claim(p,t,caller:w)
        try ageHealthAttempt(a); try checkHealth()
        let inbox = try call("session_inbox",["project_id":p["id"]!],w)
        let delivery = try XCTUnwrap((inbox["deliveries"] as! [JSON]).first { ($0["message"] as? JSON)?["origin"] as? String == "system" })
        XCTAssertEqual(delivery["push_state"] as? String,"unavailable");XCTAssertEqual(delivery["state"] as? String,"queued")
        XCTAssertTrue((delivery["push_reason"] as? String ?? "").contains("gets no queue relay"))
        XCTAssertTrue((try health(p,t)["native_wake"] as? String ?? "").contains("never gets this request by its queue relay"))
    }
    /// CL-414: a repeat of an answered check cannot set a wait on the next holder.
    func testWorkHealthRepeatedAnswerAfterTakeoverChangesNothing() throws {
        let p = try project(), t = try ready(p), first = try native(p,"repeat-old",domain:"repeat-old"), next = try native(p,"repeat-new",domain:"repeat-new")
        let a = try claim(p,t,caller:first); try ageHealthAttempt(a); try checkHealth()
        let mid = try health(p,t)["request_id"] as! String
        XCTAssertEqual(try respondHealth(p,t,request:mid,caller:first)["outcome"] as? String,"resumed")
        _ = try call("work_takeover",["project_id":p["id"]!,"task_id":t["id"]!,"expected_revision":healthTask(p,t)["revision"]!,"reason":"Explicit takeover for this fixture"],next)
        let before = try healthTask(p,t), messages = try healthRows("message",task:t).count
        let replay = try call("work_health_respond",["project_id":p["id"]!,"task_id":t["id"]!,"request_id":mid,"expected_revision":before["revision"]!,"known_wait":"Old holder wait"],first)
        XCTAssertEqual(replay["outcome"] as? String,"stale_request");XCTAssertEqual(replay["replayed"] as? Bool,true)
        let after = try healthTask(p,t)
        XCTAssertEqual(after["revision"] as? Int,before["revision"] as? Int);XCTAssertEqual(try healthRows("message",task:t).count,messages,"No reply row")
        XCTAssertNil((after["work_health"] as? JSON)?["reported_wait"]);XCTAssertTrue((try health(p,t)["known_waits"] as? [JSON] ?? []).isEmpty)
    }
    func testWorkHealthRepeatedAnswerOfAnOlderCheckLeavesTheOpenCheck() throws {
        let p = try project(), t = try ready(p), w = try native(p,"repeat-older",domain:"repeat-older"), a = try claim(p,t,caller:w)
        try ageHealthAttempt(a); try checkHealth()
        let older = try health(p,t)["request_id"] as! String
        XCTAssertEqual(try respondHealth(p,t,request:older,caller:w)["outcome"] as? String,"resumed")
        // The same holder repeats its answer with no newer check: this stays a valid repeat.
        let same = try call("work_health_respond",["project_id":p["id"]!,"task_id":t["id"]!,"request_id":older,"expected_revision":healthTask(p,t)["revision"]!,"known_wait":"Runner"],w)
        XCTAssertEqual(same["outcome"] as? String,"resumed");XCTAssertEqual((try health(p,t)["known_waits"] as? [JSON])?.first?["reason"] as? String,"Runner")
        _ = try call("work_health_respond",["project_id":p["id"]!,"task_id":t["id"]!,"request_id":older,"expected_revision":healthTask(p,t)["revision"]!,"progress":"The wait ended"],w)
        try checkHealth(at:Date().addingTimeInterval(4000))
        let newer = try XCTUnwrap(try health(p,t)["request_id"] as? String)
        XCTAssertNotEqual(newer,older)
        let stale = try call("work_health_respond",["project_id":p["id"]!,"task_id":t["id"]!,"request_id":older,"expected_revision":healthTask(p,t)["revision"]!,"known_wait":"Runner"],w)
        XCTAssertEqual(stale["outcome"] as? String,"stale_request");XCTAssertEqual(try health(p,t)["request_id"] as? String,newer)
        XCTAssertNil((try healthTask(p,t)["work_health"] as? JSON)?["reported_wait"])
    }
    /// CL-414: a named wait stops requests, not visibility.
    func testWorkHealthKnownWaitAfterACheckpointKeepsANextCheckAndRaisesAttention() throws {
        let p = try project(), t = try ready(p), w = try native(p,"wait-visible",domain:"wait-visible"), a = try claim(p,t,caller:w), now = Date()
        try ageHealthAttempt(a); try checkHealth()
        let mid = try health(p,t)["request_id"] as! String
        try healthCheckpoint(p,t,a,w,step:1)
        XCTAssertEqual(try call("work_health_respond",["project_id":p["id"]!,"task_id":t["id"]!,"request_id":mid,"expected_revision":healthTask(p,t)["revision"]!,"known_wait":"Runner"],w)["outcome"] as? String,"resumed")
        var view = try health(p,t)
        XCTAssertNotNil(view["next_check_at"]);XCTAssertEqual(view["attention"] as? Bool,false);XCTAssertNil(view["request_id"])
        let notes = try healthNotes(t).count
        try checkHealth(at:now.addingTimeInterval(120))
        view = try health(p,t)
        XCTAssertNotNil(view["next_check_at"]);XCTAssertEqual(view["attention"] as? Bool,false)
        let revision = try healthTask(p,t)["revision"] as? Int
        try checkHealth(at:now.addingTimeInterval(180))
        XCTAssertEqual(try healthTask(p,t)["revision"] as? Int,revision,"An unchanged tick writes nothing")
        try checkHealth(at:now.addingTimeInterval(1300))
        view = try health(p,t)
        XCTAssertEqual(view["attention"] as? Bool,true,"A stall stays visible");XCTAssertEqual(view["reported_wait_overdue"] as? Bool,true)
        XCTAssertNotNil(view["next_check_at"]);XCTAssertNil(view["request_id"]);XCTAssertEqual(try healthNotes(t).count,notes,"The wait still stops requests")
        try healthCheckpoint(p,t,a,w,step:2)
        try checkHealth(at:now.addingTimeInterval(1400))
        view = try health(p,t)
        XCTAssertEqual(view["attention"] as? Bool,false);XCTAssertNil(view["reported_wait_overdue"]);XCTAssertTrue((view["known_waits"] as? [JSON] ?? []).isEmpty);XCTAssertNotNil(view["next_check_at"])
    }
    func testWorkHealthResumeAfterAPauseStartsTheNamedWaitIntervalAgain() throws {
        let p = try project(), t = try ready(p), w = try native(p,"wait-pause",domain:"wait-pause"), a = try claim(p,t,caller:w), now = Date()
        try ageHealthAttempt(a); try checkHealth()
        let mid = try health(p,t)["request_id"] as! String
        try healthCheckpoint(p,t,a,w,step:1)
        XCTAssertEqual(try call("work_health_respond",["project_id":p["id"]!,"task_id":t["id"]!,"request_id":mid,"expected_revision":healthTask(p,t)["revision"]!,"known_wait":"Runner"],w)["outcome"] as? String,"resumed")
        XCTAssertEqual(try health(p,t)["attention"] as? Bool,false)
        let paused = try call("project_settings_save",["project_id":p["id"]!,"expected_revision":p["revision"]!,"work_health_settings":["enabled":false,"inactivity_minutes":15,"response_grace_minutes":15]])
        _ = try call("project_settings_save",["project_id":p["id"]!,"expected_revision":paused["revision"]!,"work_health_settings":["enabled":true,"inactivity_minutes":15,"response_grace_minutes":15]])
        let notes = try healthNotes(t).count
        // The wait is older than one 900 s interval here, and the resume starts the interval at this page.
        try checkHealth(at:now.addingTimeInterval(1300))
        var view = try health(p,t)
        XCTAssertEqual(view["attention"] as? Bool,false,"A resume does not raise the flag at once");XCTAssertNil(view["reported_wait_overdue"]);XCTAssertFalse((view["known_waits"] as? [JSON] ?? []).isEmpty)
        try checkHealth(at:now.addingTimeInterval(2100))
        XCTAssertEqual(try health(p,t)["attention"] as? Bool,false,"Still inside the new interval")
        try checkHealth(at:now.addingTimeInterval(2300))
        view = try health(p,t)
        XCTAssertEqual(view["attention"] as? Bool,true,"A full interval after the resume the stall shows");XCTAssertEqual(view["reported_wait_overdue"] as? Bool,true)
        XCTAssertNil(view["request_id"]);XCTAssertEqual(try healthNotes(t).count,notes,"The wait still stops requests")
    }
    func testWorkHealthParkedAndBlockedTicketsWithNoHolderGetNoCheck() throws {
        let p = try project(), now = Date()
        for category in ["parked","blocked"] {
            let t = try ready(p), o = try native(p,"\(category)-orchestrator",domain:"\(category)-o")
            let group = try orchestratedHealthTriage(p,[t],o)
            try setHealthStatus(t,category)
            try setTriageClock(group,now.addingTimeInterval(-6000))
            try checkHealth(at:now);try checkHealth(at:now.addingTimeInterval(1300))
            XCTAssertTrue(try healthNotes(t).isEmpty,category);XCTAssertEqual(try health(p,t)["state"] as? String,"inactive");XCTAssertNil(try health(p,t)["next_check_at"])
            // An open check ends with its own outcome.
            let open = try ready(p)
            let g2 = try orchestratedHealthTriage(p,[open],try native(p,"\(category)-second",domain:"\(category)-s"))
            try setHealthStatus(open,"active");try setTriageClock(g2,now.addingTimeInterval(-6000))
            try checkHealth(at:now);try checkHealth(at:now.addingTimeInterval(1300))
            let mid = try XCTUnwrap(try health(p,open)["request_id"] as? String)
            try setHealthStatus(open,category);try checkHealth(at:now.addingTimeInterval(1400))
            XCTAssertEqual((try router.dbQueue.read {try router.record($0,mid,type:"message")}["health_request"] as? JSON)?["outcome"] as? String,"ticket_\(category)")
            XCTAssertNil(try health(p,open)["request_id"])
        }
    }
    func testWorkHealthHeldAndReviewTicketsKeepChecksAndRelayLimits() throws {
        let p = try project(), held = try ready(p), review = try ready(p), queued = try ready(p), now = Date()
        let bridge = Caller(role:"owner",installation:"native-bridge",projectIDs:[])
        let o = try native(p,"limits-orchestrator",domain:"limits-o"), w = try native(p,"limits-worker",domain:"limits-w")
        let group = try orchestratedHealthTriage(p,[held,review,queued],o), a = try claim(p,held,caller:w)
        try setHealthStatus(review,"review")
        try setHealthStatus(held,"queued") // A held ticket keeps its check whatever its status says.
        try ageHealthAttempt(a,by:3000); try setTriageClock(group,now.addingTimeInterval(-3000))
        var relays = 0
        for cycle in 1...5 {
            try triageCheckpoint(p,group,o,progress:"Triage cycle \(cycle)")
            let date = now.addingTimeInterval(Double(cycle) * 4000)
            try checkHealth(at:date); try checkHealth(at:date.addingTimeInterval(1300))
            for delivery in try healthRelays(o) {
                relays += 1
                XCTAssertEqual(delivery["task_id"] as? String ?? (delivery["message"] as? JSON)?["task_id"] as? String,review["id"] as? String)
                _ = try call("delivery_record",["delivery_id":delivery["id"]!,"state":"transport_written","receipt":["bytes":1]],bridge)
            }
        }
        XCTAssertEqual(relays,3,"The CL-389 limit per target stays")
        XCTAssertEqual((try health(p,review)["current_target"] as? JSON)?["kind"] as? String,"orchestration")
        XCTAssertNotNil(try health(p,review)["request_id"])
        XCTAssertEqual((try health(p,held)["current_target"] as? JSON)?["kind"] as? String,"attempt")
        XCTAssertEqual(try healthNotes(held).first?["kind"] as? String,"work_health")
        XCTAssertEqual(try healthRelays(w).count,1,"One request relays to the holder until its progress changes")
        XCTAssertTrue(try healthNotes(queued).isEmpty)
    }

    func testWorkHealthOpenRequestEndsWhenTheTicketBecomesQueued() throws {
        let p = try project(), t = try ready(p), now = Date()
        let o = try native(p,"ended-orchestrator",domain:"ended-o")
        let group = try orchestratedHealthTriage(p,[t],o)
        try setHealthStatus(t,"review"); try setTriageClock(group,now.addingTimeInterval(-3000))
        try checkHealth(at:now)
        let mid = try XCTUnwrap(try health(p,t)["request_id"] as? String)
        XCTAssertEqual(try healthRelays(o).count,1,"A relay waits for the bridge")
        try setHealthStatus(t,"queued")
        try checkHealth(at:now.addingTimeInterval(30))
        XCTAssertTrue(try healthRelays(o).isEmpty,"The ended request starts no turn")
        let request = try XCTUnwrap(try router.dbQueue.read {try router.record($0,mid,type:"message")}["health_request"] as? JSON)
        XCTAssertEqual(request["outcome"] as? String,"ticket_queued"); XCTAssertNotNil(request["outcome_note_id"])
        let view = try health(p,t)
        XCTAssertNil(view["request_id"]); XCTAssertNil(view["deadline"]); XCTAssertEqual(view["state"] as? String,"inactive"); XCTAssertEqual(view["attention"] as? Bool,false)
        let notes = try healthNotes(t)
        XCTAssertEqual(notes.count,2,"The request and one outcome note")
        XCTAssertTrue(try XCTUnwrap(notes.first {$0["id"] as? String == request["outcome_note_id"] as? String}?["body"] as? String).contains("Queued"))
        let revision = try healthTask(p,t)["revision"] as? Int
        try checkHealth(at:now.addingTimeInterval(5000))
        XCTAssertEqual(try healthNotes(t).count,2,"No later check"); XCTAssertEqual(try healthTask(p,t)["revision"] as? Int,revision,"A later tick writes nothing")
        XCTAssertTrue(try healthRelays(o).isEmpty)
        let late = try respondHealth(p,t,request:mid,caller:o)
        XCTAssertEqual(late["outcome"] as? String,"ticket_queued"); XCTAssertEqual(late["replayed"] as? Bool,true)
    }

    func testWorkHealthReleasedAttemptRequestOutsideATriageEndsWithAnOutcome() throws {
        let p = try project(), t = try ready(p), w = try native(p,"ended-worker",domain:"ended-w"), a = try claim(p,t,caller:w)
        try ageHealthAttempt(a); try checkHealth()
        let mid = try XCTUnwrap(try health(p,t)["request_id"] as? String)
        try releaseHealthAttempt(p,a,w)
        XCTAssertEqual(try healthTask(p,t)["status_category"] as? String,"queued")
        try checkHealth(at:Date().addingTimeInterval(30))
        XCTAssertEqual((try router.dbQueue.read {try router.record($0,mid,type:"message")}["health_request"] as? JSON)?["outcome"] as? String,"ticket_queued")
        XCTAssertNil(try health(p,t)["request_id"])
        XCTAssertTrue(try healthRelays(w).isEmpty)
    }

    func testWorkHealthAttentionFromAnEarlierReplyClearsWhenQueued() throws {
        let p = try project(), t = try ready(p), now = Date()
        let o = try native(p,"attention-orchestrator",domain:"attention-o")
        let group = try orchestratedHealthTriage(p,[t],o)
        try setHealthStatus(t,"review"); try setTriageClock(group,now.addingTimeInterval(-3000))
        try checkHealth(at:now)
        _ = try respondHealth(p,t,request:try health(p,t)["request_id"] as! String,caller:o)
        XCTAssertEqual((try healthTask(p,t)["work_health"] as? JSON)?["attention"] as? Bool,true,"A reply is not progress")
        try setHealthStatus(t,"queued")
        let notes = try healthNotes(t).count
        try checkHealth(at:now.addingTimeInterval(30))
        XCTAssertEqual((try healthTask(p,t)["work_health"] as? JSON)?["attention"] as? Bool,false)
        XCTAssertEqual(try healthNotes(t).count,notes,"No open request, so no outcome note")
    }

    func testWorkHealthRespondAcceptsKnownWaitWithNoProgressAndStopsRequestsUntilProgress() throws {
        let p = try project(), t = try ready(p), w = try native(p,"wait-only",domain:"wait-only"), a = try claim(p,t,caller:w), now = Date()
        try ageHealthAttempt(a); try checkHealth()
        let mid = try XCTUnwrap(try health(p,t)["request_id"] as? String)
        var input: JSON = ["project_id":p["id"]!,"task_id":t["id"]!,"request_id":mid,"expected_revision":try healthTask(p,t)["revision"]!]
        assertCode("INVALID_INPUT") { _ = try self.call("work_health_respond",input,w) }
        input["known_wait"] = "   "
        assertCode("INVALID_INPUT") { _ = try self.call("work_health_respond",input,w) }
        input["known_wait"] = "runner session"
        XCTAssertEqual(try call("work_health_respond",input,w)["outcome"] as? String,"resumed")
        var view = try health(p,t)
        XCTAssertEqual((view["known_waits"] as? [JSON])?.first?["reason"] as? String,"runner session")
        let reply = try XCTUnwrap(try healthRows("message",task:t).first {$0["reply_to"] as? String == mid})
        XCTAssertTrue(try XCTUnwrap(reply["body"] as? String).contains("runner session"))
        let notes = try healthNotes(t).count
        for seconds in [4000.0,8000,20000] { try checkHealth(at:now.addingTimeInterval(seconds)) }
        XCTAssertEqual(try healthNotes(t).count,notes,"No further request during the wait")
        view = try health(p,t)
        XCTAssertNil(view["request_id"]); XCTAssertNotNil(view["next_check_at"],"The wait stops requests, not the next check")
        XCTAssertEqual(view["attention"] as? Bool,true);XCTAssertEqual((view["known_waits"] as? [JSON])?.count,1)
        // New progress ends the wait, and the next check is due again.
        try healthCheckpoint(p,t,a,w,step:7)
        try checkHealth(at:now.addingTimeInterval(24000))
        view = try health(p,t)
        XCTAssertTrue((view["known_waits"] as? [JSON] ?? []).isEmpty)
        XCTAssertNotNil(view["request_id"]); XCTAssertGreaterThan(try healthNotes(t).count,notes)
    }

    func testWorkHealthCatalogAndCheckTextAgreeOnKnownWait() throws {
        let p = try project(), t = try ready(p), w = try native(p,"catalog-wait",domain:"catalog-wait"), a = try claim(p,t,caller:w)
        let tool = try XCTUnwrap((try call("tool_catalog",[:],w)["tools"] as! [JSON]).first {$0["name"] as? String == "work_health_respond"})
        let schema = try XCTUnwrap(tool["inputSchema"] as? JSON), properties = try XCTUnwrap(schema["properties"] as? JSON)
        XCTAssertNotNil(properties["known_wait"]); XCTAssertNotNil(properties["progress"])
        XCTAssertFalse((schema["required"] as? [String] ?? []).contains("progress"))
        XCTAssertTrue(try XCTUnwrap(tool["description"] as? String).contains("progress, known_wait or both"))
        try ageHealthAttempt(a); try checkHealth()
        XCTAssertTrue(try XCTUnwrap(try healthNotes(t).first?["body"] as? String).contains("known_wait for a known wait"))
    }

    func testGeneratedMixedWorkHealthOutcomesMatchBaseline() throws {
        enum Ticket: String, CaseIterable {
            case missingEpic, nullEpic, claimed, waiting, review, released, parked, closed, queued, fresh
        }
        struct Cohort {
            let order: [Ticket]
            let tasks: [Ticket: JSON]
            let attempts: [Ticket: JSON]
            let handlers: [Ticket: Caller]
        }
        let started = Date()
        let reference = Date(timeIntervalSince1970: 1_700_000_000)
        let quiet = reference.addingTimeInterval(-1_500)
        let project = try self.project()
        let projectID = try XCTUnwrap(project["id"] as? String)
        var cohorts: [Cohort] = []
        var identities = [projectID: "health-project"]
        for rotation in [0, 3, 7] {
            let cases = Ticket.allCases
            let order = Array(cases.dropFirst(rotation)) + Array(cases.prefix(rotation))
            var tasks: [Ticket: JSON] = [:]
            var attempts: [Ticket: JSON] = [:]
            var handlers: [Ticket: Caller] = [:]
            for scenario in order {
                let label = "health-\(rotation)-\(scenario.rawValue)"
                let task = try ready(project, kind: scenario == .review ? "question" : "work")
                let taskID = try XCTUnwrap(task["id"] as? String)
                tasks[scenario] = task
                identities[taskID] = "\(label)-task"
                switch scenario {
                case .missingEpic, .nullEpic, .claimed, .waiting, .released, .fresh:
                    let handler = try native(project, label, domain: label)
                    let attempt = try claim(project, task, caller: handler)
                    if scenario == .waiting {
                        try healthCheckpoint(project, task, attempt, handler, wait: "Fixture build queue")
                    }
                    let clock = scenario == .fresh ? reference.addingTimeInterval(-60) : quiet
                    try setAttemptClock(attempt, clock)
                    attempts[scenario] = attempt
                    handlers[scenario] = handler
                case .review:
                    let author = try claim(project, task)
                    var input = auth(project, author)
                    input["acceptance_revision"] = task["acceptance_revision"]
                    input["evidence_manifest"] = ["kind": "decision", "decision": ["text": "Synthetic health review target"]]
                    let submission = try call("work_submit", input)
                    let reviewer = try native(project, label, domain: label, provider: "claude")
                    let attempt = try reviewClaim(project, submission, reviewer)
                    try setAttemptClock(attempt, quiet)
                    attempts[scenario] = attempt
                    handlers[scenario] = reviewer
                    identities[try XCTUnwrap(submission["manifest_id"] as? String)] = "\(label)-manifest"
                case .parked:
                    let coordinator = try native(project, label, domain: label)
                    let triage = try orchestratedHealthTriage(project, [task], coordinator)
                    try setHealthStatus(task, "review")
                    try setTriageClock(triage, quiet)
                    handlers[scenario] = coordinator
                    identities[try XCTUnwrap(triage["id"] as? String)] = "\(label)-triage"
                case .closed:
                    try setHealthStatus(task, "done")
                case .queued:
                    break
                }
                if let attempt = attempts[scenario] {
                    identities[try XCTUnwrap(attempt["id"] as? String)] = "\(label)-attempt"
                }
                if let handler = handlers[scenario] {
                    identities[try XCTUnwrap(handler.sessionID)] = "\(label)-handler"
                }
            }
            cohorts.append(.init(order: order, tasks: tasks, attempts: attempts, handlers: handlers))
        }

        let legacyIDs = try cohorts.flatMap { cohort in
            try [Ticket.missingEpic, .nullEpic].map { try XCTUnwrap(cohort.tasks[$0]?["id"] as? String) }
        }
        try router.dbQueue.writeWithoutTransaction { db in
            for (index, id) in legacyIDs.enumerated() {
                // These retained envelopes predate the required-Epic command boundary.
                if index.isMultiple(of: 2) {
                    try db.execute(sql: "UPDATE records SET data=json_remove(data,'$.epic_id') WHERE id=?", arguments: [id])
                } else {
                    try db.execute(sql: "UPDATE records SET data=json_set(data,'$.epic_id',NULL) WHERE id=?", arguments: [id])
                }
            }
        }
        func legacyEnvelopes() throws -> [Data] {
            try router.dbQueue.read { db in
                try legacyIDs.map { id in
                    try XCTUnwrap(Data.fetchOne(db, sql: "SELECT CAST(data AS BLOB) FROM records WHERE id=?", arguments: [id]))
                }
            }
        }
        let originalLegacy = try legacyEnvelopes()

        func sweep(_ date: Date) throws -> Int {
            var pages = 0
            // One finite pass over all generated tickets, including page boundaries.
            for _ in 0...cohorts.count * Ticket.allCases.count / 10 {
                let result = try router.runWorkHealthChecks(at: date)
                pages += 1
                XCTAssertNil(result["deferred"], "An isolated fixture sweep should complete its page")
                XCTAssertEqual(result["deferred_count"] as? Int, 0)
                if result["has_more"] as? Bool != true { return pages }
            }
            XCTFail("The mixed fixture did not finish a bounded sweep")
            return pages
        }
        func snapshot() throws -> [[JSON]] {
            try cohorts.map { cohort in
                try cohort.order.map { scenario in
                    let task = try XCTUnwrap(cohort.tasks[scenario])
                    let stored = try healthTask(project, task)
                    let messages = try healthRows("message", task: task)
                    let checks = Set(messages.filter { $0["health_request"] != nil }.compactMap { $0["id"] as? String })
                    return [
                        "ticket": scenario.rawValue,
                        "status": try XCTUnwrap(stored["status_category"]),
                        "revision": try XCTUnwrap(stored["revision"]),
                        "attempt": stored["active_attempt_id"] ?? NSNull(),
                        "health": try health(project, task),
                        "notes": messages.filter { row in
                            row["kind"] as? String == "work_health" ||
                                checks.contains(row["reply_to"] as? String ?? "")
                        },
                    ]
                }
            }
        }
        func request(_ cohort: Cohort, _ scenario: Ticket) throws -> String {
            let task = try XCTUnwrap(cohort.tasks[scenario])
            return try XCTUnwrap(health(project, task)["request_id"] as? String, scenario.rawValue)
        }
        func outcome(_ id: String) throws -> String? {
            try router.dbQueue.read { db in
                (try router.record(db, id, type: "message")["health_request"] as? JSON)?["outcome"] as? String
            }
        }

        XCTAssertGreaterThan(try sweep(reference), 1)
        XCTAssertEqual(try legacyEnvelopes(), originalLegacy)
        let first = try snapshot()
        for cohort in cohorts {
            for scenario in [Ticket.claimed, .waiting, .review, .released, .parked] {
                let view = try health(project, XCTUnwrap(cohort.tasks[scenario]))
                let target = try XCTUnwrap(view["current_target"] as? JSON)
                XCTAssertEqual(view["state"] as? String, "awaiting_response", scenario.rawValue)
                XCTAssertEqual(target["session_id"] as? String, cohort.handlers[scenario]?.sessionID, scenario.rawValue)
                XCTAssertEqual(target["phase"] as? String, [.review, .parked].contains(scenario) ? "review" : "implementation")
                XCTAssertNotNil(view["request_id"])
            }
            let waits = try health(project, XCTUnwrap(cohort.tasks[.waiting]))["known_waits"] as? [JSON]
            XCTAssertEqual(waits?.first?["reason"] as? String, "Fixture build queue")
            for scenario in [Ticket.closed, .queued] {
                let view = try health(project, XCTUnwrap(cohort.tasks[scenario]))
                XCTAssertEqual(view["state"] as? String, "inactive", scenario.rawValue)
                XCTAssertNil(view["request_id"])
            }
            let fresh = try health(project, XCTUnwrap(cohort.tasks[.fresh]))
            XCTAssertEqual(fresh["state"] as? String, "current")
            XCTAssertNil(fresh["request_id"])
        }

        let ended = try cohorts.map { cohort in
            (try request(cohort, .released), try request(cohort, .parked))
        }
        for cohort in cohorts {
            try releaseHealthAttempt(project, XCTUnwrap(cohort.attempts[.released]), XCTUnwrap(cohort.handlers[.released]))
            try setHealthStatus(XCTUnwrap(cohort.tasks[.parked]), "parked")
        }
        _ = try sweep(reference.addingTimeInterval(1_205))
        XCTAssertEqual(try legacyEnvelopes(), originalLegacy)
        let settled = try snapshot()
        for (queued, parked) in ended {
            XCTAssertEqual(try outcome(queued), "ticket_queued")
            XCTAssertEqual(try outcome(parked), "ticket_parked")
        }

        var replies: [[JSON]] = []
        for (index, cohort) in cohorts.enumerated() {
            let claimed = try XCTUnwrap(cohort.tasks[.claimed])
            XCTAssertEqual(try health(project, claimed)["state"] as? String, "no_response")
            let requestID = try request(cohort, .claimed)
            let replacement = try native(project, "health-replacement-\(index)", domain: "health-new-\(index)")
            let newAttempt = try call("work_takeover", [
                "project_id": projectID, "task_id": try XCTUnwrap(claimed["id"]),
                "expected_revision": try XCTUnwrap(healthTask(project, claimed)["revision"]),
                "reason": "Explicit mixed-fixture handoff",
            ], replacement)
            try setAttemptClock(newAttempt, reference.addingTimeInterval(1_210))
            let replacementID = try XCTUnwrap(newAttempt["id"] as? String)
            identities[replacementID] = "health-replacement-\(index)-attempt"
            identities[try XCTUnwrap(replacement.sessionID)] = "health-replacement-\(index)-handler"
            let revision = try XCTUnwrap(healthTask(project, claimed)["revision"] as? Int)
            let late = try respondHealth(project, claimed, request: requestID, caller: XCTUnwrap(cohort.handlers[.claimed]))
            XCTAssertEqual(late["outcome"] as? String, "fresh_claim_or_handoff_required")
            let retained = try healthTask(project, claimed)
            XCTAssertEqual(retained["active_attempt_id"] as? String, replacementID)
            XCTAssertEqual(retained["revision"] as? Int, revision)

            let waiting = try XCTUnwrap(cohort.tasks[.waiting])
            let holder = try XCTUnwrap(cohort.handlers[.waiting])
            let input: JSON = [
                "project_id": projectID, "task_id": try XCTUnwrap(waiting["id"]),
                "request_id": try request(cohort, .waiting),
                "expected_revision": try XCTUnwrap(healthTask(project, waiting)["revision"]),
                "known_wait": "Awaiting the synthetic check runner",
            ]
            let commandID = uuid()
            let reply = try call("work_health_respond", input, holder, command: commandID)
            XCTAssertEqual(reply["outcome"] as? String, "resumed")
            let replay = try call("work_health_respond", input, holder, command: commandID)
            XCTAssertEqual(try jsonString(replay), try jsonString(reply))
            let waits = try health(project, waiting)["known_waits"] as? [JSON] ?? []
            XCTAssertTrue(waits.contains { $0["reason"] as? String == "Awaiting the synthetic check runner" })
            replies.append([late, reply])
        }

        // Preserve semantic identities and cross-record references, including
        // UUIDs printed in notes. Only generated IDs, progress hashes and
        // fields stamped by the actual wall clock need normalization.
        let uuidPattern = try NSRegularExpression(pattern: #"(?i)\b[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\b"#)
        let clockFields: Set<String> = ["last_seen", "created_at", "updated_at", "baseline_at", "observed_at",
                                        "next_check_at", "outcome_at", "since", "started_at"]
        let tokenFields: Set<String> = ["progress_token", "relayed_progress_token"]
        let dateParser = ISO8601DateFormatter()
        func wallClockDate(_ value: Any?) -> Date? {
            guard let string = value as? String, let date = dateParser.date(from: string),
                  abs(date.timeIntervalSince(started)) < 600 else { return nil }
            return date
        }
        var opaque: [String: String] = [:]
        func alias(_ key: String, kind: String) -> String {
            if let known = identities[key] ?? opaque[key] { return known }
            let assigned = "\(kind)-\(opaque.count)"
            opaque[key] = assigned
            return assigned
        }
        func normalize(_ value: Any, key: String = "") -> Any {
            if let object = value as? JSON {
                var sorted: JSON = [:]
                for name in object.keys.sorted() { sorted[name] = normalize(object[name]!, key: name) }
                if object["last_response_id"] != nil, let baseline = wallClockDate(object["baseline_at"]),
                   let dueStamp = object["next_check_at"] as? String, let due = dateParser.date(from: dueStamp) {
                    // The command stamps baseline and due in successive wall-clock reads.
                    let delay = due.timeIntervalSince(baseline)
                    XCTAssertTrue((1_200...1_201).contains(delay), "A reply grants one inactivity interval")
                    sorted["next_check_at"] = "<wall-clock-plus-inactivity>"
                }
                return sorted
            }
            if let array = value as? [Any] { return array.map { normalize($0, key: key) } }
            guard let string = value as? String else { return value }
            if tokenFields.contains(key), !string.isEmpty { return alias(string, kind: "progress-token") }
            if clockFields.contains(key), wallClockDate(string) != nil {
                return "<wall-clock>"
            }
            let source = string as NSString
            let matches = uuidPattern.matches(in: string, range: NSRange(location: 0, length: source.length))
            let replacements = matches.map { ($0.range, alias(source.substring(with: $0.range), kind: "generated-id")) }
            let changed = NSMutableString(string: string)
            for (range, replacement) in replacements.reversed() { changed.replaceCharacters(in: range, with: replacement) }
            return changed as String
        }
        let observed = try jsonString(normalize(["initial": first, "settled": settled, "replies": replies, "final": snapshot()] as JSON))
        let bytes = Data((observed + "\n").utf8)
        let environment = ProcessInfo.processInfo.environment
        if let output = environment["CHECKLIST_P530_HEALTH_OUTPUT"] {
            try bytes.write(to: URL(fileURLWithPath: output))
        }
        if let baseline = environment["CHECKLIST_P530_HEALTH_BASELINE"] {
            let expected = try Data(contentsOf: URL(fileURLWithPath: baseline))
            XCTAssertTrue(bytes == expected, "Normalized health outcomes differ from the base production run")
        }
    }
}
