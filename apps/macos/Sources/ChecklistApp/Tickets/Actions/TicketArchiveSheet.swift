import ChecklistOwner
import ChecklistStyle
import Foundation
import SwiftUI

struct TicketArchiveSheet: View {
    let context: TicketFormContext
    @State private var reason = ""

    private var target: TicketActionTarget { context.target }
    private var preview: TicketArchivePreview? {
        guard let preview = context.session.preview, preview.revision == target.revision else { return nil }
        return preview
    }

    var body: some View {
        TicketSheetFrame(title: target.archived ? "Unarchive ticket" : "Archive ticket", context: context) {
            VStack(alignment: .leading, spacing: Spacing.group) {
                if target.archived { unarchive }
                else if let preview { review(preview) }
                else { awaitingPreview }
            }
        }
        .task(id: target.revision?.version) {
            if !target.archived, preview == nil { requestPreview() }
        }
    }

    private var awaitingPreview: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            Text("Read the file-retention impact before archiving.")
            Button("Read file-retention preview", action: requestPreview).disabled(!context.canWrite)
        }
    }

    private var unarchive: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            Text("Restore this ticket to the normal ticket list. Previously cleaned originals stay unavailable.")
            TextField("Reason (optional)", text: $reason, axis: .vertical)
            Button("Unarchive", action: restore)
                .disabled(!context.canWrite || target.locked || reason.utf8.count > 4000)
                .buttonStyle(.borderedProminent)
        }
    }

    private func review(_ preview: TicketArchivePreview) -> some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            LabeledContent("Eligible original files", value: Self.bytes(preview.cleanBytes))
            LabeledContent("Retained files", value: Self.bytes(preview.retainedBytes))
            LabeledContent("Held files", value: Self.bytes(preview.heldBytes))
            if !preview.holdReasons.isEmpty {
                Text(preview.holdReasons.joined(separator: " · ")).foregroundStyle(.secondary).textSelection(.enabled)
            }
            Text("An archive can keep every file. Cleanup removes eligible originals after the grace period. An unarchive cannot recover cleaned originals.")
                .checklistFont(.micro).foregroundStyle(.secondary)
            archiveButtons(preview)
        }
    }

    private func archiveButtons(_ preview: TicketArchivePreview) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Button("Archive and keep files") { archive(preview, clean: false) }
            if preview.cleanBytes > 0 {
                Button("Archive and clean eligible originals", role: .destructive) {
                    archive(preview, clean: true)
                }
            }
            Button("Refresh preview", action: requestPreview).buttonStyle(.link)
        }.disabled(!context.canWrite || target.locked)
    }

    private func archive(_ preview: TicketArchivePreview, clean: Bool) {
        context.run { try preview.confirmation(clean: clean) }
    }

    private func requestPreview() {
        guard let revision = target.revision, !target.archived, !target.locked else { return }
        context.run(TicketMutation(method: .preview, form: .preview, revision: revision, fields: [:]))
    }

    private func restore() {
        guard let revision = target.revision, target.archived, !target.locked else { return }
        let text = reason.trimmingCharacters(in: .whitespacesAndNewlines)
        var fields: [String: WatchValue] = ["action": .string("unarchive")]
        if !text.isEmpty { fields["reason"] = .string(text) }
        context.run(TicketMutation(method: .archive, form: .other, revision: revision, fields: fields))
    }

    private static func bytes(_ value: Int64) -> String {
        ByteCountFormatter.string(fromByteCount: value, countStyle: .file)
    }
}
