import ChecklistOwner
import ChecklistStyle
import SwiftUI

struct MediaTypeEditor: View {
    let api: MediaClient
    let existing: WatchValue?
    let committed: (String) -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var title = ""
    @State private var starter = MediaStarter.generic
    @State private var definition = ""
    @State private var rubric = ""
    @State private var editingSchema = false
    @State private var status = MediaCommandState()
    @State private var issue: String?

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            Text(existing == nil ? "New review type" : "Edit review type").checklistFont(.title)
            fields.disabled(status.running || status.hasPending)
            if let issue { MediaError(message: issue) }
            MediaCommandFeedback(status: status, recover: recover)
            HStack {
                Spacer()
                Button("Cancel", role: .cancel) { dismiss() }.disabled(status.running)
                Button("Save draft", action: send)
                    .buttonStyle(.borderedProminent)
                    .disabled(title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || status.running || status.hasPending)
            }
        }
        .padding(Spacing.page)
        .frame(width: 570)
        .onAppear(perform: populate)
        .interactiveDismissDisabled(status.running || status.hasPending)
    }

    private var fields: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            TextField("Name", text: $title)
            if existing == nil {
                starterPicker
            }
            DisclosureGroup("Definition and rubric", isExpanded: $editingSchema) {
                Text("Definition").checklistFont(.bodyStrong)
                TextEditor(text: $definition).font(.body.monospaced()).frame(height: 160)
                    .accessibilityLabel("Definition")
                Text("Rubric").checklistFont(.bodyStrong)
                TextEditor(text: $rubric).font(.body.monospaced()).frame(height: 80)
                    .accessibilityLabel("Rubric")
            }
        }
    }

    private var starterPicker: some View {
        Picker("Starter", selection: $starter) {
            ForEach(MediaStarter.allCases) { Text($0.rawValue).tag($0) }
        }
        .onChange(of: starter) { _, _ in updateDefinition() }
    }

    private func recover(_ retry: Bool) {
        Task { complete(await status.recover(using: api, retry: retry)) }
    }

    private func send() { Task { await save() } }

    private func populate() {
        guard let existing else { updateDefinition(); return }
        title = existing["draft_revision"]["schema"].text("name") ?? existing.text("title") ?? ""
        definition = mediaJSON(existing["draft_revision"]["schema"])
        rubric = existing["draft_revision"]["rubric"].string ?? ""
    }

    private func updateDefinition() { definition = mediaJSON(starter.schema(title: title)) }

    private func save() async {
        do {
            issue = nil
            let name = title.trimmingCharacters(in: .whitespacesAndNewlines)
            let schema = try JSONDecoder().decode(WatchValue.self, from: Data(definition.utf8))
            guard case .object(var schemaFields) = schema else { throw MediaDefinitionError.invalid }
            schemaFields["name"] = .string(name)
            var fields: [String: WatchValue] = ["title": .string(name), "schema": .object(schemaFields)]
            fields["rubric"] = .string(rubric)
            let id = try existing?.requiredText("id")
            if let id, let existing {
                fields["type_id"] = .string(id)
                fields["expected_revision"] = .integer(try existing.requiredRevision())
            }
            let command = MediaCommand(title: "Save draft", method: id == nil ? "media_type_create" : "media_type_revise",
                                       subject: id ?? name, fields: fields)
            complete(await status.send(command, using: api))
        } catch {
            issue = "Enter a JSON object for the definition."
        }
    }

    private func complete(_ data: WatchValue?) {
        guard let data else { return }
        guard let id = data["id"].string else { issue = "The server returned no review type ID."; return }
        committed(id)
    }
}

private enum MediaDefinitionError: Error { case invalid }

func mediaJSON(_ value: WatchValue) -> String {
    guard value != .null else { return "" }
    let encoder = JSONEncoder()
    encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
    return (try? encoder.encode(value)).map { String(decoding: $0, as: UTF8.self) } ?? ""
}

struct MediaTypeAdoption: View {
    let api: MediaClient
    let type: WatchValue
    let committed: () -> Void

    var body: some View {
        if let command = try? adoption() {
            VStack(alignment: .leading, spacing: Spacing.control) {
                Text(type["draft_revision"].text("title") ?? "Draft definition")
                    .checklistFont(.sectionTitle)
                ScrollView {
                    Text(mediaJSON(type["draft_revision"]["schema"]))
                        .font(.body.monospaced()).textSelection(.enabled)
                }.frame(maxHeight: 240)
                MediaCommandDialog(api: api, command: command) { _ in committed() }
            }.padding(Spacing.control)
        } else {
            MediaError(message: "The draft revision could not be verified.")
                .padding(Spacing.page)
        }
    }

    private func adoption() throws -> MediaCommand {
        let id = try type.requiredText("id")
        return MediaCommand(title: "Adopt this revision", method: "media_type_adopt", subject: id, fields: [
            "type_id": .string(id), "expected_revision": .integer(try type.requiredRevision()),
            "type_revision_id": .string(try type.requiredText("draft_revision_id")),
            "observed_type_token": .string(try type.requiredText("observed_type_token"))
        ])
    }
}
