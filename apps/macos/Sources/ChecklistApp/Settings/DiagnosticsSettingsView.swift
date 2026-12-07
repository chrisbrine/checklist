import ChecklistOwner
import SwiftUI

struct DiagnosticsSettingsView: View {
    let client: StorageClient
    @State private var busy = false
    @State private var error: String?

    var body: some View {
        Section("Diagnostics") {
            Button("Save redacted diagnostics…") { Task { await export() } }.disabled(busy)
            Text("Exports aggregate record counts and service version information.")
                .foregroundStyle(.secondary)
            if busy { ProgressView().controlSize(.small) }
            if let error { Text(error) }
        }
    }

    private func export() async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        do {
            let report = RedactedDiagnostics.make(try await client.read("diagnostics_summary"))
            try Task.checkCancellation()
            saveStorageJSON(report, suggestion: "Checklist-diagnostics.json")
            error = nil
        } catch where !Task.isCancelled { self.error = storageError(error) }
        catch {}
    }
}

enum RedactedDiagnostics {
    static func make(_ source: WatchValue) -> WatchValue {
        let counts = ["project", "task", "message", "request", "attachment", "review", "review_request", "finding",
                      "manifest", "source_capture", "source_execution", "checkpoint", "command_receipt"]
        let safeCounts = Dictionary(uniqueKeysWithValues: counts.compactMap { key -> (String, WatchValue)? in
            guard let value = source["record_counts"][key].integer, value >= 0 else { return nil }
            return (key, .integer(value))
        })
        let safeVersion = source["service"]["version"].string.flatMap { candidate in
            candidate.split(separator: ".", omittingEmptySubsequences: false).count == 3 &&
                candidate.split(separator: ".").count == 3 &&
                candidate.utf8.allSatisfy { (48...57).contains($0) || $0 == 46 } ? candidate : nil
        }
        var service: [String: WatchValue] = [:]
        service["version"] = safeVersion.map(WatchValue.string)
        service["build_number"] = source["service"]["build_number"].integer.map(WatchValue.integer)
        return .object(["schema_version": .integer(1), "record_counts": .object(safeCounts), "service": .object(service)])
    }
}
