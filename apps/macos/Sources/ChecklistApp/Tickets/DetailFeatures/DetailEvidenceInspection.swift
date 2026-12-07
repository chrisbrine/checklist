import ChecklistOwner
import ChecklistStyle
import SwiftUI

package struct DetailEvidenceInspection: View {
    private let file: EvidenceFile
    private let name: String
    @State private var textOpen = false
    @State private var text: String?
    @State private var textIssue: String?

    package init(file: EvidenceFile, name: String) {
        self.file = file
        self.name = name
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            if ["md", "markdown", "txt", "log"].contains((name as NSString).pathExtension.lowercased()) {
                textDisclosure
            }
            DetailTestResultInspection(file: file, name: name)
        }
    }

    private var textDisclosure: some View {
        DisclosureGroup("Read text", isExpanded: $textOpen) { textContent }
            .task(id: textOpen) { await readTextIfNeeded() }
    }

    private func readTextIfNeeded() async {
        if textOpen && text == nil { await readText() }
    }

    @ViewBuilder private var textContent: some View {
        if let text { DetailText(text) }
        else if let textIssue { Text(textIssue) }
        else { ProgressView() }
    }

    private func readText() async {
        let url = file.url
        let work = Task.detached {
            let handle = try FileHandle(forReadingFrom: url)
            defer { try? handle.close() }
            let data = try handle.read(upToCount: 128 * 1024 + 1) ?? Data()
            guard data.count <= 128 * 1024, let text = String(data: data, encoding: .utf8)
            else { throw DetailTestResultError.unsupported }
            return text
        }
        do {
            let value = try await withTaskCancellationHandler { try await work.value } onCancel: { work.cancel() }
            try Task.checkCancellation()
            text = value
        } catch {
            if !Task.isCancelled { textIssue = "The attachment cannot be displayed as UTF-8 text." }
        }
    }
}
