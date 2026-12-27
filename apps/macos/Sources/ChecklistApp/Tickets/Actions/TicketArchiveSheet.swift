import ChecklistOwner
import ChecklistStyle
import ChecklistTrustedControls
import Foundation
import SwiftUI

package struct TicketArchiveSheet: View {
    let context: TicketFormContext
    let entry: CommitEntry
    @State private var reason = ""

    package init(context: TicketFormContext, entry: CommitEntry = .native) {
        self.context = context
        self.entry = entry
    }

    private var target: TicketActionTarget { context.target }
    private var preview: TicketArchivePreview? {
        guard let preview = context.session.preview, preview.revision == target.revision else { return nil }
        return preview
    }

    package var body: some View {
        TicketSheetFrame(title: target.archived ? "Unarchive ticket" : "Archive ticket", context: context) {
            VStack(alignment: .leading, spacing: Spacing.group) {
                if target.archived { unarchive }
                else if let preview { review(preview) }
                else { awaitingPreview }
            }
        }
        .task(id: target.revision?.version) {
            if entry == .native, !target.archived, preview == nil { requestPreview() }
        }
    }

    private var awaitingPreview: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            Text("Read the file-retention impact before archiving.")
            CommitButton("Preview what will be cleaned up", key: "preview", entry: entry,
                         style: (false, false, context.canWrite), action: requestPreview)
        }
    }

    private var unarchive: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            Text("Restore this ticket to the normal ticket list. Previously cleaned originals stay unavailable.")
            TextField("Reason (optional)", text: $reason, axis: .vertical)
            CommitButton("Unarchive", key: "unarchive", entry: entry,
                         style: (true, false, context.canWrite && !target.locked && reason.utf8.count <= 4000),
                         action: restore)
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
            let canAct = context.canWrite && !target.locked
            CommitButton("Archive and keep files", key: "archive-keep", entry: entry,
                         style: (false, false, canAct)) { archive(preview, clean: false) }
            if preview.cleanBytes > 0 {
                CommitButton("Archive and clean eligible originals", key: "archive-clean", entry: entry,
                             style: (false, true, canAct)) { archive(preview, clean: true) }
            }
            CommitButton("Refresh preview", key: "refresh-preview", entry: entry,
                         style: (false, false, canAct), action: requestPreview)
        }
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
