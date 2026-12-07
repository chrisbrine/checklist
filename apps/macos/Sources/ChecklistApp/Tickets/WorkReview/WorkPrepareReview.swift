import AppKit
import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct WorkPrepareReview: View {
    let read: WorkReviewRead
    let request: WorkReviewRequest
    @Environment(\.dismiss) private var dismiss
    @State private var instruction: String?
    @State private var issue: String?
    @State private var copied = false
    @State private var visible = true
    @State private var validating = false

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            Text("Prepare independent review").checklistFont(.title)
            LabeledContent("Gate", value: request.label)
            if let issue { Text(issue).foregroundStyle(.secondary).checklistFont(.caption) }
            if let instruction {
                ScrollView {
                    Text(instruction).checklistFont(.code).textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }.frame(maxHeight: 220)
                Text("Paste into an eligible, independent conversation. It must connect and claim the exact gate.")
                    .foregroundStyle(.secondary).checklistFont(.caption)
            } else if issue == nil { ProgressView().controlSize(.small) }
            actions
        }
        .padding(Spacing.page).frame(width: 600)
        .task { await prepare() }
        .onDisappear { visible = false }
    }

    private var actions: some View {
        HStack {
            Button("Close") { dismiss() }.keyboardShortcut(.cancelAction)
            Spacer()
            if instruction != nil {
                Button(copied ? "Copied" : "Copy instruction", action: copy)
                    .disabled(validating)
            }
        }
    }

    private func prepare() async {
        do {
            instruction = try await verifiedInstruction()
        } catch { if !Task.isCancelled { issue = workIssue(error) } }
    }

    private func copy() { Task { await copyValidatedInstruction() } }

    private func copyValidatedInstruction() async {
        validating = true
        defer { validating = false }
        do {
            let value = try await verifiedInstruction()
            guard visible else { return }
            NSPasteboard.general.clearContents()
            copied = NSPasteboard.general.setString(value, forType: .string)
            issue = nil
        } catch { if visible { copied = false; issue = workIssue(error) } }
    }

    private func verifiedInstruction() async throws -> String {
        let packet = try await read.reviewContext(request)
        try Task.checkCancellation()
        guard packet["task"]["current_manifest_id"].string.opaqueID == request.manifest,
              let actual = WorkReviewRequest(packet["review_request"], ticket: read.ticket, manifest: request.manifest.rawValue),
              actual.canPrepare, actual.revision == request.revision else { throw ClientError.stale }
        return try workReviewInstruction(request, ticket: read.ticket, title: packet["task"].text("key"))
    }
}

func workReviewInstruction(_ request: WorkReviewRequest, ticket: WatchID, title: String?) throws -> String {
    let fields = ["project_id": ticket.project, "task_id": ticket.id, "review_request_id": request.id.rawValue,
                  "target_manifest_id": request.manifest.rawValue, "gate": request.gate]
    let encoder = JSONEncoder()
    encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
    let selectors = String(decoding: try encoder.encode(fields), as: UTF8.self)
    let heading = title.map { "Review Checklist ticket \($0)." } ?? "Review the selected Checklist ticket."
    return """
    \(heading)

    Connect through Checklist MCP as an independent reviewer. Read the exact review context, claim the review gate if eligible, and assess its recorded submission and requirements. Record only the verdict supported by your checks.

    Use these exact selectors:
    \(selectors)
    """
}
