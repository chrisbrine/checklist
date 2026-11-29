import Foundation
import GRDB
import SQLite3

private func pruneMilliseconds(since start: DispatchTime, until end: DispatchTime = .now()) -> Double {
    Double(end.uptimeNanoseconds - start.uptimeNanoseconds) / 1_000_000
}

/// Collected inside the writer callback. Reported after its queue is released.
final class RoutinePruneWriterTiming {
    private var started: (date: Date, uptime: DispatchTime)?
    private var durationMS = 0.0
    private var activities = ["begin": 0.0, "body": 0.0, "deadline_check": 0.0,
                              "commit": 0.0, "rollback": 0.0, "finish": 0.0]

    func beginHold() {
        let uptime = DispatchTime.now()
        started = (Date(), uptime)
    }

    func endHold() -> [String: Double] {
        if let started {
            durationMS = pruneMilliseconds(since: started.uptime)
            activities["finish"] = max(0, durationMS - activities.values.reduce(0, +))
        }
        return activities
    }

    func step(work: String, outcome: String) -> CommandRouter.RoutinePruneTurn.Step? {
        started.map {
            .init(work: work, resource: "writer", startedAt: $0.date, durationMS: durationMS,
                  activitiesMS: activities, outcome: outcome)
        }
    }

    func transaction<T>(_ db: Database, deadline: MaintenanceDeadline, _ body: () throws -> T) throws -> T {
        try deadline.check()
        do {
            try measure("begin") { try db.beginTransaction(.immediate) }
            let value = try measure("body") {
                try deadline.check()
                return try body()
            }
            try measure("deadline_check") { try deadline.check() }
            // A successful commit is final even if the flush outlasts the budget.
            try measure("commit") { try db.commit() }
            return value
        } catch {
            // An interrupted write can already have rolled back inside sqlite3_step.
            // An explicit rollback must run to completion after the deadline.
            try measure("rollback") {
                sqlite3_progress_handler(db.sqliteConnection, 0, nil, nil)
                try db.rollback()
            }
            throw error
        }
    }

    private func measure<T>(_ phase: String, _ body: () throws -> T) rethrows -> T {
        let start = DispatchTime.now()
        defer { activities[phase] = pruneMilliseconds(since: start) }
        return try body()
    }
}

extension CommandRouter {
    public struct RoutinePruneTurn: Sendable {
        public struct Step: Sendable {
            public let work: String
            public let resource: String
            public let startedAt: Date
            public let durationMS: Double
            public let activitiesMS: [String: Double]
            public let outcome: String
        }

        public let nextDelay: TimeInterval
        public let counts: [String: Int]
        public let steps: [Step]
        public let cursorAfter: Int64?
    }

    public func runRoutinePruneTurn(batchLimit: inout Int, cursorAfter: Int64? = nil) throws -> RoutinePruneTurn {
        batchLimit = max(1, min(Self.pruneBatch, batchLimit))
        var steps: [RoutinePruneTurn.Step] = []
        let counts = try pruneRoutineRecords(batchLimit: batchLimit, cursorAfter: cursorAfter, observeStep: { steps.append($0) })
        if counts.budgetStops > 0 && counts.commandResults == 0 {
            batchLimit = max(1, batchLimit / 2)
        } else if counts.commandResults == batchLimit {
            batchLimit = min(Self.pruneBatch, batchLimit * 2)
        }
        let delay: TimeInterval
        if counts.budgetStops > 0 { delay = 5 }
        else if counts.commandResults > 0 || counts.cursorAfter != nil ||
                  counts.cleanupPreviews == Self.pruneBatch || counts.attachmentReadResults == Self.attachmentReadPruneBatch { delay = 2 }
        else { delay = Self.routinePruneInterval }
        return RoutinePruneTurn(nextDelay: delay, counts: [
            "cursors": counts.cursors, "command_results": counts.commandResults,
            "cleanup_previews": counts.cleanupPreviews, "attachment_read_results": counts.attachmentReadResults,
            "budget_stops": counts.budgetStops
        ], steps: steps, cursorAfter: counts.cursorAfter)
    }

    @discardableResult
    func pruneRoutineRecords(now: Date = Date(), stepBudget: TimeInterval? = nil,
                             batchLimit: Int = CommandRouter.pruneBatch, cursorAfter: Int64? = nil,
                             beforeCommandApply: (() throws -> Void)? = nil,
                             afterCommandMutation: ((Database) throws -> Void)? = nil,
                             observeStep: ((RoutinePruneTurn.Step) -> Void)? = nil) throws -> PruneCounts {
        let lease = try storageAdmission.acquire()
        defer { lease.finish() }
        let reader = try openMaintenanceReader()
        defer { try? reader.close() }
        var counts = PruneCounts(cursorAfter: cursorAfter)
        func placeholders(_ count: Int) -> String { Array(repeating: "?", count: count).joined(separator: ",") }
        func batches(_ rows: [Int64]) -> [ArraySlice<Int64>] {
            let size = Self.routinePruneRowsPerStatement
            return stride(from: 0, to: rows.count, by: size).map { rows[$0..<min($0 + size, rows.count)] }
        }

        func prepare<T>(_ label: String, seconds: TimeInterval, _ select: (Database) throws -> T) throws -> T? {
            let startedAt = Date()
            let started = DispatchTime.now()
            let deadline = MaintenanceDeadline(seconds: seconds)
            var outcome = "failed"
            defer {
                observeStep?(.init(work: label, resource: "reader", startedAt: startedAt,
                                   durationMS: pruneMilliseconds(since: started), activitiesMS: [:], outcome: outcome))
            }
            do {
                try deadline.check()
                let result = try reader.read { db in
                    try deadline.withProgressHandler(db) { try select(db) }
                }
                try deadline.check()
                outcome = "completed"
                return result
            } catch {
                guard isMaintenanceDeferral(error) else { throw error }
                counts.budgetStops += 1
                outcome = "deferred"
                return nil
            }
        }

        func apply<T>(_ label: String, seconds: TimeInterval,
                      _ body: (Database, MaintenanceDeadline) throws -> T) throws -> T? {
            let timing = RoutinePruneWriterTiming()
            let deadline = MaintenanceDeadline(seconds: seconds, pruneTiming: timing)
            var outcome = "failed"
            defer {
                if let step = timing.step(work: label, outcome: outcome) { observeStep?(step) }
            }
            let result = try withUserInitiatedMaintenanceWriter(label: label, deadline: deadline) { db, deadline in
                try timing.transaction(db, deadline: deadline) { try body(db, deadline) }
            }
            if result == nil { counts.budgetStops += 1 }
            outcome = result == nil ? "deferred" : "committed"
            return result
        }

        let time = now.timeIntervalSince1970
        let readBudget = stepBudget ?? Self.routinePruneStepBudget
        let writeBudget = stepBudget ?? Self.routinePruneWriterBudget
        // The mark uses its own budget and commits separately from destructive steps.
        let mark = try prepare("routine_prune_prepare_retention_mark", seconds: Self.routinePruneStepBudget) {
            try Self.prepareCommandRetentionMark($0, now: time)
        }
        if let mark, let replacement = mark.replacement {
            _ = try apply("routine_prune_retention_mark", seconds: Self.routinePruneWriterBudget) { db, _ in
                try Self.applyCommandRetentionMark(db, previous: mark.previous, replacement: replacement)
            }
        }

        let cursorCutoff = time - Self.cursorRowRetention
        if let page = try prepare("routine_prune_prepare_cursors", seconds: readBudget, { db in
            try Self.prepareCursorPrunePage(db, cutoff: cursorCutoff, after: cursorAfter)
        }) {
            var finished = true
            for rows in batches(page.expired) {
                let removed = try apply("routine_prune_cursors", seconds: writeBudget) { db, _ in
                    try db.execute(sql: Self.cursorPruneDeleteSQL(placeholders: placeholders(rows.count)),
                                   arguments: StatementArguments(rows) + StatementArguments([cursorCutoff]))
                    return db.changesCount
                }
                guard let removed else {
                    finished = false
                    break
                }
                counts.cursors += removed
                counts.cursorAfter = rows.last
            }
            if finished { counts.cursorAfter = page.next }
        }
        if let cutoff = mark?.cutoff, readBudget > 0,
           let fence = try apply("routine_prune_protection_fence", seconds: Self.routinePruneWriterBudget, { db, deadline in
               try Self.routinePruneFence(db, cutoff: cutoff, deadline: deadline)
           }),
           let rows = try prepare("routine_prune_prepare_command_results", seconds: readBudget, { db in
               try Int64.fetchAll(db, sql: Self.prunableCommandResultsSQL + " LIMIT ?",
                                  arguments: [cutoff, Self.prunedResult, batchLimit])
           }), !rows.isEmpty {
            try beforeCommandApply?()
            counts.commandResults = try apply("routine_prune_command_results", seconds: writeBudget) { db, deadline in
                guard try Self.routinePruneToken(db) == fence else { throw MaintenanceStepDeferred() }
                var changed = 0
                for batch in batches(rows) {
                    try deadline.check()
                    try db.execute(sql: "UPDATE commands SET result=? WHERE rowid IN (\(placeholders(batch.count)))",
                                   arguments: StatementArguments([Self.prunedResult]) + StatementArguments(batch))
                    changed += db.changesCount
                }
                try afterCommandMutation?(db)
                return changed
            } ?? 0
        }

        let previewCutoff = StoredClock.shared.string(from: now.addingTimeInterval(-Self.cleanupPreviewRetention))
        let preview = RoutineCanonicalRecordRetirement.cleanupPreview
        if let previews = try prepare("routine_prune_prepare_cleanup_previews", seconds: readBudget, { db in
            try Int64.fetchAll(db, sql: preview.selectionSQL + " LIMIT ?", arguments: [previewCutoff, Self.pruneBatch])
        }), !previews.isEmpty {
            counts.cleanupPreviews = try apply("routine_prune_cleanup_previews", seconds: writeBudget) { db, deadline in
                var changed = 0
                for batch in batches(previews) {
                    try deadline.check()
                    // Recheck only the selected IDs so a refreshed preview keeps its lease.
                    let sql = preview.deletionSQL(placeholders: placeholders(batch.count))
                    try db.execute(sql: sql, arguments: StatementArguments(batch) + StatementArguments([previewCutoff]))
                    changed += db.changesCount
                }
                return changed
            } ?? 0
        }
        if let receipts = try prepare("routine_prune_prepare_attachment_read_results", seconds: readBudget, {
            try legacyAttachmentReadPruneRows($0)
        }), !receipts.isEmpty {
            counts.attachmentReadResults = try apply("routine_prune_attachment_read_results", seconds: writeBudget) { db, deadline in
                try pruneAttachmentReadResults(db, rows: receipts, deadline: deadline)
            } ?? 0
        }
        return counts
    }

    private struct PruneToken: Equatable {
        let protection: Int64
        let external: Int64
    }

    private static func routinePruneToken(_ db: Database) throws -> PruneToken {
        guard let protection = try Int64.fetchOne(db, sql: "SELECT generation FROM temp.checklist_prune_protection"),
              let external = try Int64.fetchOne(db, sql: "PRAGMA main.data_version") else {
            throw MaintenanceStepDeferred()
        }
        return PruneToken(protection: protection, external: external)
    }

    private static func routinePruneFence(_ db: Database, cutoff: Int64, deadline: MaintenanceDeadline) throws -> PruneToken {
        if try Bool.fetchOne(db, sql: "SELECT EXISTS(SELECT 1 FROM sqlite_temp_master WHERE name='checklist_prune_protection')") != true {
            try installRoutinePruneFence(db, deadline: deadline)
        }
        try deadline.check()
        try db.execute(sql: "UPDATE temp.checklist_prune_protection SET cutoff=? WHERE cutoff < ?",
                       arguments: [cutoff, cutoff])
        return try routinePruneToken(db)
    }

    private static func installRoutinePruneFence(_ db: Database, deadline: MaintenanceDeadline) throws {
        // Invalidate plans when a new protection can affect aged results.
        // Removing a protection can leave a result for the next scan. New jobs
        // for ordinary recent commands do not force a scan of all storage jobs.
        // The journal rolls back with the writer transaction. Other SQLite
        // connections invalidate through main.data_version.
        let oldParent = "CASE WHEN old.type='storage_job' THEN " + pruneJobParentSQL("old") + " ELSE '' END"
        let newParent = "CASE WHEN new.type='storage_job' THEN " + pruneJobParentSQL("new") + " ELSE '' END"
        let cutoff = "(SELECT cutoff FROM checklist_prune_protection)"
        let canProtect = """
            CASE WHEN new.type='storage_job' THEN
              CASE WHEN NOT json_valid(new.data) THEN 1
                   ELSE EXISTS(SELECT 1 FROM main.commands c WHERE c.rowid <= \(cutoff)
                     AND c.command_id=CAST(json_extract(new.data,'$.parent_command_id') AS TEXT)
                     AND c.principal=CAST(json_extract(new.data,'$.parent_principal') AS TEXT)) END
            ELSE 0 END
            """
        let bump = "UPDATE checklist_prune_protection SET generation=generation+1;"
        let statements = [
            "CREATE TEMP TABLE checklist_prune_protection(generation INTEGER NOT NULL, cutoff INTEGER NOT NULL)",
            "INSERT INTO checklist_prune_protection VALUES (0, 0)",
            "CREATE TEMP TRIGGER checklist_prune_storage_insert AFTER INSERT ON main.records WHEN \(canProtect) BEGIN \(bump) END",
            """
            CREATE TEMP TRIGGER checklist_prune_storage_update AFTER UPDATE OF type,data ON main.records
            WHEN CASE WHEN \(canProtect) THEN (\(newParent)) IS NOT (\(oldParent)) ELSE 0 END BEGIN \(bump) END
            """,
            "CREATE TEMP TRIGGER checklist_prune_command_update AFTER UPDATE ON main.commands WHEN MIN(old.rowid,new.rowid) <= \(cutoff) BEGIN \(bump) END",
            "CREATE TEMP TRIGGER checklist_prune_command_delete AFTER DELETE ON main.commands WHEN old.rowid <= \(cutoff) BEGIN \(bump) END",
            """
            CREATE TEMP TRIGGER checklist_prune_projection_insert AFTER INSERT ON main.metadata
            WHEN new.key GLOB '\(MediaRoundDeletionHistory.progressPrefix)*' BEGIN \(bump) END
            """,
            """
            CREATE TEMP TRIGGER checklist_prune_projection_update AFTER UPDATE OF key ON main.metadata
            WHEN new.key GLOB '\(MediaRoundDeletionHistory.progressPrefix)*' BEGIN \(bump) END
            """,
        ]
        // Short DDL statements can each finish before the VM calls its handler.
        // Check between statements while keeping installation atomic.
        for statement in statements {
            try deadline.check()
            try db.execute(sql: statement)
        }
    }
}
