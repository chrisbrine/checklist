import ChecklistOwner
import ChecklistTransport

package struct ArchiveStoragePolicy {
    package var preset: String
    package var threshold: String
    package var budget: String
    package var unit: Int64

    package init(_ value: WatchValue = .null) {
        preset = value["preset"].string ?? "clean_large_managed_on_archive"
        let large = value["large_original_bytes"].integer ?? 20 * 1_048_576
        let retained = value["retained_budget_bytes"].integer ?? 50 * 1_048_576
        unit = large.isMultiple(of: 1_048_576) && retained.isMultiple(of: 1_048_576) ? 1_048_576 : 1
        threshold = String(large / unit)
        budget = String(retained / unit)
    }

    package static func observed(_ value: WatchValue) -> Self? {
        guard let preset = value["preset"].string, ["clean_large_managed_on_archive", "keep_originals"].contains(preset),
              let threshold = value["large_original_bytes"].integer, threshold > 0,
              let budget = value["retained_budget_bytes"].integer, budget >= 0 else { return nil }
        return Self(value)
    }

    package var value: WatchValue? {
        guard ["clean_large_managed_on_archive", "keep_originals"].contains(preset),
              let threshold = Int64(threshold), let budget = Int64(budget), threshold > 0, budget >= 0 else { return nil }
        let large = threshold.multipliedReportingOverflow(by: unit)
        let retained = budget.multipliedReportingOverflow(by: unit)
        guard !large.overflow, !retained.overflow else { return nil }
        return .object(["preset": .string(preset), "large_original_bytes": .integer(large.partialValue),
                        "retained_budget_bytes": .integer(retained.partialValue)])
    }
}

package struct ClosedStoragePolicy {
    package var done: Bool
    package var purge: Bool
    package var days: Int64

    package init(_ value: WatchValue = .null) {
        done = value["done_evidence_enabled"].bool ?? true
        purge = value["closed_purge_enabled"].bool ?? true
        days = value["closed_days"].integer ?? 15
    }

    package var value: WatchValue {
        .object(["done_evidence_enabled": .boolean(done), "closed_purge_enabled": .boolean(purge), "closed_days": .integer(days)])
    }
}
