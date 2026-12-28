import Foundation

// The two controls share a unit. Compare quantities before picking a common
// display unit so a change to the budget cannot rescale a draft threshold.
struct ArchiveDraftSize {
    private static let mib: Int64 = 1_048_576
    private let text: String
    private let unit: String
    private let bytes: Int64?

    private init(_ key: String, _ values: [String: String]) {
        text = values[key] ?? ""
        unit = values["unit"] ?? "bytes"
        let multiplier: Int64 = unit == "mib" ? Self.mib : 1
        bytes = Int64(text).flatMap {
            let product = $0.multipliedReportingOverflow(by: multiplier)
            return product.overflow ? nil : product.partialValue
        }
    }

    private var label: String { text + (unit == "mib" ? " MiB" : " bytes") }

    static func restore(baseline: [String: String], edits: [String: String], into group: inout StorageGroup) {
        let proposed = baseline.merging(edits) { _, edit in edit }
        var sizes: [String: Self] = [:]
        for key in ["threshold", "budget"] {
            let original = Self(key, baseline)
            let draft = Self(key, proposed)
            let current = Self(key, group.values)
            let edited = draft.bytes != original.bytes
            sizes[key] = edited ? draft : current
            if edited && current.bytes != original.bytes && current.bytes != draft.bytes {
                group.add("Current " + key.storageLabel, current.label)
                group.tone = "warning"
            }
        }
        let preferred = edits["unit"] ?? group.values["unit"]
        let useMiB = preferred == "mib" && sizes.values.allSatisfy { $0.fitsMiB }
        let unit = useMiB ? "mib" : "bytes"
        group.values["unit"] = unit
        for (key, size) in sizes {
            let amount = size.render(key, unit: unit, in: &group)
            group.values[key] = amount
        }
    }

    private var fitsMiB: Bool { bytes?.isMultiple(of: Self.mib) ?? (unit == "mib") }

    private func render(_ key: String, unit requested: String, in group: inout StorageGroup) -> String {
        if unit == requested { return text }
        guard let bytes else {
            // A partial or overflowing input must never become valid in a
            // smaller unit. Keep the old value visible and require correction.
            group.add("Draft " + key.storageLabel, label)
            group.tone = "warning"
            return ""
        }
        return String(requested == "mib" ? bytes / Self.mib : bytes)
    }
}
