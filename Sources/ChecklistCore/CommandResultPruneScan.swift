import Foundation
import GRDB

extension CommandRouter {
    /// Owned by one routine lane. The fence binds cached parent keys to the
    /// same writer connection, age cutoff and protection generation.
    public struct CommandResultPruneScan: Sendable {
        var fence: PruneToken?
        var parentThrough: Int64?
        var parentAfter: Int64?
        var parentPageSize = CommandRouter.commandPruneParentPageSize
        var parentsReady = false
        var invalidParent = false
        var parents = Set<Data>()
        var commandAfter: Int64?
        var commandPageSize = CommandRouter.commandPrunePageSize

        public init() {}

        mutating func useFence(_ next: PruneToken) {
            if fence != next {
                self = Self()
                fence = next
            }
        }

        mutating func captureParents(_ db: Database, deadline: MaintenanceDeadline,
                                     pageLimit: Int = 1) throws {
            guard !parentsReady else { return }
            if parentThrough == nil { parentThrough = try Int64.fetchOne(db, sql: "SELECT MAX(rowid) FROM records") }
            guard let parentThrough else { parentsReady = true; return }
            let size = parentPageSize
            for _ in 0..<pageLimit {
                try deadline.check()
                let page = try CommandRouter.pruneRowIDPage(db, table: "records", after: parentAfter,
                                                            through: parentThrough, size: size)
                guard let last = page.last else { parentsReady = true; return }
                let lower = parentAfter == nil ? "" : " AND r.rowid > ?"
                var arguments = StatementArguments([last])
                if let parentAfter { arguments += StatementArguments([parentAfter]) }
                let keys = try Optional<Data>.fetchAll(db, sql: """
                    SELECT CAST((\(CommandRouter.pruneJobParentSQL("r"))) AS BLOB)
                    FROM records r NOT INDEXED WHERE r.rowid <= ?\(lower) AND r.type='storage_job'
                    """, arguments: arguments)
                try deadline.check()
                for key in keys {
                    guard let key else { invalidParent = true; parentsReady = true; return }
                    if !key.isEmpty { parents.insert(key) }
                }
                parentAfter = last
                if !page.full || last == parentThrough { parentsReady = true; return }
            }
        }

        func selectCommands(_ db: Database, cutoff: Int64, after: Int64?, limit: Int) throws -> (rows: [Int64], next: Int64?) {
            guard limit > 0, parentsReady, !invalidParent else { return ([], nil) }
            let page = try CommandRouter.pruneRowIDPage(db, table: "commands", after: after,
                                                        through: cutoff, size: commandPageSize)
            guard let last = page.last else { return ([], nil) }
            let lower = after == nil ? "" : " AND c.rowid > ?"
            var arguments = StatementArguments([last])
            if let after { arguments += StatementArguments([after]) }
            arguments += StatementArguments([CommandRouter.prunedResult])
            let candidates = try Row.fetchCursor(db, sql: """
                SELECT c.rowid, CAST(json_array(c.command_id,c.principal) AS BLOB)
                FROM commands c NOT INDEXED WHERE c.rowid <= ?\(lower) AND \(CommandRouter.commandPruneEligibilitySQL)
                  AND NOT EXISTS (SELECT 1 FROM metadata
                                  WHERE key=\(CommandRouter.commandPruneProjectionKeySQL)
                                    AND key GLOB '\(MediaRoundDeletionHistory.progressPrefix)*')
                ORDER BY c.rowid
                """, arguments: arguments)
            var rows: [Int64] = []
            while let row = try candidates.next() {
                let key: Data = row[1]
                guard !parents.contains(key) else { continue }
                let id: Int64 = row[0]
                rows.append(id)
                if rows.count == limit { return (rows, id) }
            }
            return (rows, page.full ? last : nil)
        }
    }

    /// Limit raw rowids before filtering so sparse eligible rows cannot turn
    /// a LIMIT on results into an unbounded scan. Only internal table names enter here.
    private static func pruneRowIDPage(_ db: Database, table: String, after: Int64?,
                                       through: Int64, size: Int) throws -> (last: Int64?, full: Bool) {
        let lower = after == nil ? "" : " AND rowid > ?"
        var arguments = StatementArguments([through])
        if let after { arguments += StatementArguments([after]) }
        arguments += StatementArguments([size])
        let bounds = try Row.fetchOne(db, sql: """
            SELECT MAX(rowid), COUNT(*) FROM (
                SELECT rowid FROM \(table) NOT INDEXED WHERE rowid <= ?\(lower) ORDER BY rowid LIMIT ?
            )
            """, arguments: arguments)
        let last: Int64? = bounds?[0]
        let visited: Int? = bounds?[1]
        return (last, visited == size)
    }
}
