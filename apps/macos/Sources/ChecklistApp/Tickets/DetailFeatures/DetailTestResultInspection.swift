import ChecklistOwner
import ChecklistStyle
import SwiftUI

package struct DetailTestResultInspection: View {
    private let file: EvidenceFile
    private let name: String
    @State private var summary: DetailTestResult?
    @State private var issue: String?
    @State private var loadID: UUID?

    package init(file: EvidenceFile, name: String) {
        self.file = file
        self.name = name
    }

    package var body: some View {
        if ["xml", "trx", "log", "txt"].contains((name as NSString).pathExtension.lowercased()) {
            VStack(alignment: .leading, spacing: Spacing.small) {
                Button("Read test results") { loadID = UUID() }.buttonStyle(.link)
                if let summary { results(summary) }
                if let issue { Text(issue).foregroundStyle(.secondary) }
            }
            .task(id: loadID) { if loadID != nil { await read() } }
        }
    }

    func results(_ result: DetailTestResult) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Text("\(result.format.rawValue) · \(result.total) total · \(result.passed) passed · \(result.failed) failed · \(result.skipped) skipped · \(result.other) other")
                .monospacedDigit()
            Text("Verified attachment \(file.sha256)").textSelection(.enabled)
            ForEach(Array(result.warnings.enumerated()), id: \.offset) { _, warning in Text(warning) }
            failureNames(result.failingNames)
        }.checklistFont(.caption)
    }

    @ViewBuilder private func failureNames(_ names: [String]) -> some View {
        if !names.isEmpty {
            DisclosureGroup("Failing tests (\(names.count))") {
                ForEach(Array(names.prefix(100).enumerated()), id: \.offset) { _, test in
                    Text(verbatim: test).textSelection(.enabled)
                }
            }
        }
    }

    private func read() async {
        issue = nil
        let url = file.url
        let work = Task.detached(priority: .userInitiated) {
            let handle = try FileHandle(forReadingFrom: url)
            defer { try? handle.close() }
            let data = try handle.read(upToCount: DetailTestResultParser.maxBytes + 1) ?? Data()
            return try DetailTestResultParser.parse(data)
        }
        do {
            let result = try await withTaskCancellationHandler { try await work.value } onCancel: { work.cancel() }
            try Task.checkCancellation()
            summary = result
        } catch {
            if !Task.isCancelled { issue = error.localizedDescription }
        }
    }
}
