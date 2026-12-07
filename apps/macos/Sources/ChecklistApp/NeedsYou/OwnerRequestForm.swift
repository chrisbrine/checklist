import AppKit
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct OwnerRequestForm<Evidence: View, Attachments: View>: View {
    let request: OwnerRequest
    @Binding var draft: RequestDraft
    let canRespond: Bool
    var client: ChecklistClient? = nil
    @ViewBuilder let evidence: () -> Evidence
    @ViewBuilder let attachments: () -> Attachments

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.section) {
            heading
            evidence()
            if !request.allowed.isEmpty {
                answerFields.disabled(!canRespond)
            }
            OwnerResponseHistory(request: request, client: client)
        }
    }

    private var heading: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Text(request.title)
                .checklistFont(.pageTitle)
                .accessibilityAddTraits(.isHeader)
                .fixedSize(horizontal: false, vertical: true)
                .textSelection(.enabled)
            HStack(spacing: Spacing.small) {
                StatusPill(name: stateLabel, category: request.allowed.isEmpty ? "done" : "blocked")
                Text(formLabel).checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            }
            if let instructions = request.instructions {
                Text(instructions).checklistFont(.body).lineSpacing(Spacing.tight)
                    .fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
            }
            OwnerCheckInstructions(command: spec["command"])
            exactTarget
        }
    }

    private var stateLabel: String {
        request.record["state"].string.map(label) ?? label(request.entry.status.rawValue)
    }

    private var formLabel: String {
        let kind = request.entry.id.kind == .review ? "Owner review" : "Request"
        return "\(kind) · Form \(request.record["form_revision"].integer ?? 0)"
    }

    @ViewBuilder private var exactTarget: some View {
        if request.review != .null {
            OwnerDetailSection(title: "Exact review target") {
                facts(request.review["target_manifest"], fields: ["id", "sha256"])
            }
        }
        DisclosureGroup("Form and target details") {
            facts(request.record, fields: ["state", "revision", "form_revision", "form_identity", "review_request_id",
                                           "target_manifest_id", "target_attachment_id", "target_sha256"])
                .padding(.top, Spacing.small)
        }
        .checklistFont(.callout)
    }

    private var answerFields: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            ForEach(request.questions, id: \.id.opaqueID) { question in
                OwnerQuestionView(question: question, draft: $draft, command: command(for: question))
            }
            attachments()
            OwnerDetailSection(title: "Explanation or evidence notes") {
                TextField("Add an explanation…", text: $draft.explanation, axis: .vertical)
                    .accessibilityLabel("Explanation or evidence notes")
                    .textFieldStyle(.roundedBorder)
                if draft.selections.values.joined().contains("not_checked".opaqueID) {
                    Text("Give a reason. The required check stays open.")
                        .checklistFont(.callout).foregroundStyle(Color.checklistSecondaryText)
                }
            }
        }
    }

    private var spec: WatchValue { request.record["spec"] == .null ? request.record : request.record["spec"] }

    private func command(for question: RequestQuestion) -> WatchValue {
        spec["questions"].array.first { $0["id"].string.opaqueID == question.id.opaqueID }?["command"] ?? .null
    }
}

private struct OwnerQuestionView: View {
    let question: RequestQuestion
    @Binding var draft: RequestDraft
    let command: WatchValue

    var body: some View {
        OwnerDetailSection(title: question.prompt + (question.required ? " *" : "")) {
            OwnerCheckInstructions(command: command)
            if question.type != "text" {
                ForEach(question.options, id: \.id.opaqueID) { option in
                    optionButton(option)
                }
            }
            if question.type == "text" || question.custom {
                TextField(question.type == "text" ? "Your answer…" : "Or give a custom answer…",
                          text: Binding(get: { draft.text[id] ?? "" }, set: updateText), axis: .vertical)
                    .accessibilityLabel(question.type == "text" ? question.prompt : "Custom answer")
                    .textFieldStyle(.roundedBorder)
            }
        }
    }

    private var id: OpaqueID { question.id.opaqueID }

    private func optionButton(_ option: RequestQuestion.Option) -> some View {
        let optionID = option.id.opaqueID
        let selected = (draft.selections[id] ?? []).contains(optionID)
        return Button { choose(optionID, selected: selected) } label: {
            HStack(spacing: Spacing.small) {
                Image(systemName: optionSymbol(selected: selected))
                    .foregroundStyle(selected ? Color.checklistAccentText : Color.checklistSecondaryText)
                    .accessibilityHidden(true)
                Text(option.title).checklistFont(.body)
                    .fixedSize(horizontal: false, vertical: true)
                Spacer(minLength: 0)
            }
            .padding(Spacing.small)
            .background(selected ? ChecklistSelection.ticket : Card.background,
                        in: RoundedRectangle(cornerRadius: Radius.medium))
            .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }

    private func optionSymbol(selected: Bool) -> String {
        if question.multiple { return selected ? "checkmark.square.fill" : "square" }
        return selected ? "checkmark.circle.fill" : "circle"
    }

    private func choose(_ option: OpaqueID, selected: Bool) {
        if question.multiple {
            if selected { draft.selections[id]?.removeAll { $0 == option } }
            else { draft.selections[id, default: []].append(option) }
        } else {
            draft.selections[id] = selected ? [] : [option]
            if !selected { draft.text[id] = nil }
        }
    }

    private func updateText(_ text: String) {
        draft.text[id] = text
        if question.custom && !question.multiple && !text.isEmpty { draft.selections[id] = [] }
    }
}

private struct OwnerCheckInstructions: View {
    let command: WatchValue

    var body: some View {
        if let text = command["text"].string { instructions(text) }
    }

    private func instructions(_ text: String) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Text("Run this check").checklistFont(.bodyStrong)
            if let reason = command["reason"].string { Text(reason) }
            Text(verbatim: text).checklistFont(.codeCallout).textSelection(.enabled)
            if let directory = command["working_directory"].string { Text("In \(directory)").textSelection(.enabled) }
            if let expected = command["expected_result"].string { Text("Expected result · \(expected)") }
            Button("Copy command", systemImage: "document.on.document") {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(text, forType: .string)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .checklistCard(padding: Spacing.control)
    }
}

struct OwnerRequestFooter: View {
    let actions: [RequestResponse]
    let unavailable: Set<RequestResponse>
    let respond: (RequestResponse) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            if let primary, unavailable.contains(primary) {
                Text("Complete the required items and inspect any required evidence to send your answer.")
                    .checklistFont(.callout).foregroundStyle(Color.checklistSecondaryText)
            }
            ViewThatFits(in: .horizontal) {
                HStack { alternatives; Spacer(); send }
                VStack(alignment: .leading, spacing: Spacing.small) { alternatives; send }
            }
        }
        .padding(.horizontal, Spacing.page)
        .padding(.vertical, Spacing.control)
        .background(.bar)
    }

    private var primary: RequestResponse? {
        if actions.contains(.answer) { return .answer }
        return actions.contains(.partial) ? .partial : nil
    }

    @ViewBuilder private var send: some View {
        if let primary {
            Button(primary.title) { respond(primary) }
                .buttonStyle(.borderedProminent)
                .tint(.checklistAccent)
                .keyboardShortcut(.return, modifiers: .command)
                .disabled(unavailable.contains(primary))
        }
    }

    @ViewBuilder private var alternatives: some View {
        let otherActions = actions.filter { $0 != primary }
        if !otherActions.isEmpty {
            Menu("Other response") {
                ForEach(otherActions, id: \.self) { alternativeButton($0) }
            }
        }
    }

    private func alternativeButton(_ action: RequestResponse) -> some View {
        Button(action.title, role: action == .cancel ? .destructive : nil) { respond(action) }
            .disabled(unavailable.contains(action))
    }
}
