import ChecklistTestSupport
import Darwin
import GRDB
import XCTest
@testable import ChecklistCore

/// Test-only instrumentation on the production SQLite connection. PROFILE
/// closes a phase on the thread that ran the statement, including xSync.
private final class WriterPhaseTrace: @unchecked Sendable {
    // Sampled in serialized connection callbacks and read after they return.
    struct Clock {
        let wall = DispatchTime.now().uptimeNanoseconds
        let cpu: UInt64
        let qos = qos_class_self().rawValue

        init() {
            var value = timespec()
            precondition(clock_gettime(CLOCK_THREAD_CPUTIME_ID, &value) == 0)
            cpu = UInt64(value.tv_sec) * 1_000_000_000 + UInt64(value.tv_nsec)
        }
    }

    var enabled = false
    private var begin: Clock?
    private var body: Clock?
    private var finish: Clock?
    private var end: Clock?
    private(set) var finishKind = ""

    func reset() {
        begin = nil; body = nil; finish = nil; end = nil; finishKind = ""
    }

    func record(_ event: Database.TraceEvent) {
        guard enabled else { return }
        switch event {
        case .statement(let statement):
            if statement.sql.hasPrefix("BEGIN ") { begin = Clock() }
            if statement.sql == "COMMIT TRANSACTION" || statement.sql == "ROLLBACK TRANSACTION" {
                finish = Clock()
                finishKind = statement.sql.hasPrefix("COMMIT") ? "commit" : "rollback"
            }
        case .profile(let statement, _):
            if statement.sql.hasPrefix("BEGIN ") { body = Clock() }
            if statement.sql == "COMMIT TRANSACTION" || statement.sql == "ROLLBACK TRANSACTION" { end = Clock() }
        @unknown default:
            break
        }
    }

    var sample: (qos: UInt32, phases: [String: [String: Double]])? {
        guard let begin, let body, let finish, let end else { return nil }
        func phase(_ a: Clock, _ b: Clock) -> [String: Double] {
            ["wall_ms": Double(b.wall - a.wall) / 1_000_000, "cpu_ms": Double(b.cpu - a.cpu) / 1_000_000]
        }
        return (begin.qos, ["begin": phase(begin, body), "body": phase(body, finish), finishKind: phase(finish, end)])
    }
}

extension EvidenceAuthorityTests {
    func testMaintenanceWriterQoSMatrix() throws {
        let environment = ProcessInfo.processInfo.environment
        guard let loadCase = environment["CHECKLIST_P511_QOS_LOAD"] else {
            throw XCTSkip("Run the writer QoS fixture with an explicit load condition.")
        }
        let requireLimit = environment["CHECKLIST_P511_QOS_REQUIRE_LIMIT"] == "1"
        let project = try project(), task = try ready(project)
        let worker = try native(project, "writer-qos", domain: "writer-qos")
        _ = try claim(project, task, caller: worker)
        let taskID = try XCTUnwrap(task["id"] as? String)
        let router = try XCTUnwrap(router)
        let trace = WriterPhaseTrace()
        let holds = LockedTestState<[ServiceHoldWatchdog.Hold]>([])
        ServiceHoldWatchdog.shared.observe({ _ in }, completed: { hold in
            if ["routine_prune_cursors", "work_health_apply", "work_health_prepare"].contains(hold.work) {
                holds.withLock { $0.append(hold) }
            }
        })
        defer { ServiceHoldWatchdog.shared.observe({ _ in }) }
        router.dbQueue.writeWithoutTransaction { db in db.trace(options: [.statement, .profile], trace.record) }
        defer { router.dbQueue.writeWithoutTransaction { $0.trace(options: []) } }

        @Sendable func signalSample(work: String, lane: String, iteration: Int) throws {
            let label = work == "health" ? "work_health_apply" : "routine_prune_cursors"
            guard let hold = holds.snapshot.last(where: { $0.work == label }) else {
                if requireLimit { XCTFail("Writer did not enter for \(work) \(lane) \(iteration)") }
                print("QOS-UNENTERED \(work) \(lane) \(iteration)")
                return
            }
            var load = [Double](repeating: 0, count: 3)
            _ = getloadavg(&load, 3)
            let timings = trace.sample
            let record: JSON = [
                "load_case": loadCase, "lane": lane, "work": work, "iteration": iteration,
                "utc": StoredClock.shared.string(from: hold.startedAt), "loadavg": load,
                "hold_ms": hold.durationMS, "qos": timings.map { $0.qos as Any } ?? NSNull(),
                "phases": timings?.phases ?? [:]
            ]
            fputs("P511-QOS " + (try jsonString(record)) + "\n", stderr)
            if requireLimit {
                for observed in holds.snapshot { XCTAssertLessThan(observed.durationMS, 250, observed.work) }
                XCTAssertEqual(timings?.qos, QOS_CLASS_USER_INITIATED.rawValue, work)
                XCTAssertEqual(trace.finishKind, "commit", work)
            }
        }

        let finished = expectation(description: "QoS samples")
        let result = LockedTestState<Error?>(nil)
        // Semaphore-style completion keeps the XCTest caller from donating
        // its QoS to either of the two independently launched lanes.
        let lanes: [(String, DispatchQoS)] = [("utility", .utility), ("userInitiated", .userInitiated)]
        @Sendable func runLane(_ index: Int) {
            guard index < lanes.count else { finished.fulfill(); return }
            let (name, qos) = lanes[index]
            DispatchQueue(label: "checklist-writer-qos-\(name)", qos: qos).async {
                do {
                    for iteration in 0..<50 {
                        for work in ["empty", "cursor32", "health"] {
                            if work == "cursor32" {
                                try router.dbQueue.write { db in
                                    try db.execute(sql: """
                                        WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<32)
                                        INSERT INTO cursors(rowid, token, principal, scope, sequence, incarnation, created_at)
                                        SELECT x, 'qos-'||x, 'p', 's', 1, 'i', 0 FROM n
                                        """)
                                }
                            } else if work == "health" {
                                router.workHealthScanPosition = 0
                                try router.dbQueue.writeWithoutTransaction { db in
                                    try router.withValidatedDomainTransaction(db) {
                                        var row = try router.record(db, taskID, type: "task")
                                        row.removeValue(forKey: "work_health")
                                        try router.save(db, row, type: "task")
                                        return .commit
                                    }
                                }
                            }
                            trace.reset()
                            holds.withLock { $0.removeAll(keepingCapacity: true) }
                            trace.enabled = true
                            defer { trace.enabled = false }
                            if work == "health" {
                                _ = try router.runWorkHealthChecks()
                            } else {
                                let timing = RoutinePruneWriterTiming()
                                _ = try router.withUserInitiatedMaintenanceWriter(label: "routine_prune_cursors",
                                        deadline: .init(seconds: CommandRouter.routinePruneWriterBudget, pruneTiming: timing)) { db, deadline in
                                    try timing.transaction(db, deadline: deadline) {
                                        let ids = Array(1...32)
                                        let placeholders = ids.map { _ in "?" }.joined(separator: ",")
                                        try db.execute(sql: CommandRouter.cursorPruneDeleteSQL(placeholders: placeholders),
                                                       arguments: StatementArguments(ids) + StatementArguments([1]))
                                        return db.changesCount
                                    }
                                }
                            }
                            try signalSample(work: work, lane: name, iteration: iteration)
                            if work == "cursor32" {
                                // A deferred sample keeps the rows. Clear only
                                // the synthetic fixture before the next trial.
                                trace.enabled = false
                                try router.dbQueue.write { try $0.execute(sql: "DELETE FROM cursors") }
                            }
                        }
                    }
                    runLane(index + 1)
                } catch {
                    result.withLock { $0 = error }
                    finished.fulfill()
                }
            }
        }
        runLane(0)
        wait(for: [finished], timeout: 180)
        if let error = result.snapshot { throw error }
    }
}
