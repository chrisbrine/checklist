import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI
import UniformTypeIdentifiers

struct MediaIntakeView: View {
    let api: MediaClient
    let header: WatchValue
    var initialIntakeID: String? = nil
    let changed: () -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var input = MediaIntakeInput.lines
    @State private var text = ""
    @State private var files: [URL] = []
    @State private var uploads: [URL: MediaIntakeUpload] = [:]
    @State private var previewUploads: [MediaIntakeUpload] = []
    @State private var chooser = false
    @State private var mapping = false
    @State private var intake: WatchValue?
    @State private var rows: [MediaRow] = []
    @State private var revisionID = UUID()
    @State private var issue: String?
    @State private var loading = false
    @State private var status = MediaCommandState()

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            Text("Round intake").checklistFont(.title)
            if let issue { MediaError(message: issue) }
            if let intake { preview(intake) } else { inputControls }
            MediaCommandFeedback(status: status, recover: recover)
            if loading { ProgressView().controlSize(.small) }
            footer
        }.padding(Spacing.page).frame(width: 710)
            .task { if let initialIntakeID { await load(initialIntakeID) } }
            .interactiveDismissDisabled(busy)
            .fileImporter(isPresented: $chooser, allowedContentTypes: [.data], allowsMultipleSelection: true, onCompletion: select)
    }

    private var footer: some View {
        HStack {
            Button("Done", action: close).disabled(busy)
            Spacer()
            if intake != nil {
                Button("Start another intake", action: reset).disabled(busy)
            }
        }
    }

    private func close() { if intake != nil { changed() } else { dismiss() } }

    private var busy: Bool { status.running || status.hasPending || loading }

    private var inputControls: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            existing
            Picker("Source", selection: $input) {
                ForEach(MediaIntakeInput.allCases) { Text($0.rawValue).tag($0) }
            }.pickerStyle(.segmented)
            if input == .files { fileInput }
            else {
                TextEditor(text: $text).frame(height: 170).accessibilityLabel(input.rawValue)
                    .border(.quaternary)
            }
            Button("Preview intake") { Task { await createPreview() } }
                .buttonStyle(.borderedProminent)
                .disabled(input == .files ? files.isEmpty : text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        }.disabled(busy)
    }

    private var existing: some View {
        ForEach(header["intakes"].array.compactMap { try? MediaRow($0) }) { record in
            Button("Resume \(mediaTitle(record.record.text("state") ?? "saved")) intake") {
                Task { await load(record.id) }
            }
        }
    }

    private var fileInput: some View {
        VStack(alignment: .leading) {
            Button("Choose files…") { chooser = true }
            if !files.isEmpty {
                Text("\(files.count) selected files").checklistFont(.caption)
            }
            if declaredFields.contains("character") {
                Toggle("Map character__animation_label__direction filename tokens", isOn: $mapping)
            }
        }
    }

    private var declaredFields: [String] {
        header["type_revision"]["schema"]["fields"].array.compactMap { $0["id"].string }
    }

    private func preview(_ intake: WatchValue) -> some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            Text("\(mediaTitle(intake.text("state") ?? "Preview")) · \(intake["row_count"].display ?? String(rows.count)) rows")
                .checklistFont(.sectionTitle)
            intakeRows(intake)
            previewActions(intake)
        }.disabled(busy)
    }

    private func intakeRows(_ intake: WatchValue) -> some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: Spacing.small) {
                ForEach(rows) { rowEditor($0, intake: intake) }
            }.padding(Spacing.tight)
        }.frame(height: 270)
    }

    private func recover(_ retry: Bool) {
        Task { await receive(status.recover(using: api, retry: retry)) }
    }

    private func loadMore(_ id: String, after cursor: String) { Task { await load(id, after: cursor) } }
    private func freeze(_ intake: WatchValue) { Task { await confirm(intake) } }
    private func captureRows(_ intake: WatchValue) { Task { await capture(intake) } }

    private func rowEditor(_ row: MediaRow, intake: WatchValue) -> some View {
        MediaIntakeRowEditor(row: row, editable: intake["state"].string != "captured",
                             slots: header["type_revision"]["schema"]["slots"].array) { changes in
            Task { await revise(intake: intake, changes: changes) }
        }.id("\(row.id):\(revisionID)")
    }

    private func previewActions(_ intake: WatchValue) -> some View {
        HStack {
            if let cursor = intake["next_cursor"].string, let id = intake["id"].string {
                Button("More rows") { loadMore(id, after: cursor) }
            }
            Spacer()
            if intake["state"].string == "preview" {
                Button("Confirm frozen plan") { freeze(intake) }.buttonStyle(.borderedProminent)
            }
            if intake["confirmed_plan_id"] != .null {
                Button("Capture remaining rows") { captureRows(intake) }.buttonStyle(.borderedProminent)
            }
        }
    }

    private func select(_ result: Result<[URL], any Error>) {
        switch result {
        case .success(let urls): files = urls
        case .failure(let error): issue = ownerIssue(error)
        }
    }

    private func createPreview() async {
        loading = true
        issue = nil
        defer { loading = false }
        do {
            let round = try header.requiredText("id")
            let values = try await sourceFields(round: round)
            let fields = values.merging([
                "round_id": .string(round), "mapping": input.mapping(declared: declaredFields, filenames: mapping)
            ]) { _, new in new }
            previewUploads = input == .files ? files.compactMap { uploads[$0] } : []
            await send("media_intake_preview", subject: round, fields: fields)
        } catch is CancellationError {} catch { issue = ownerIssue(error) }
    }

    private func sourceFields(round: String) async throws -> [String: WatchValue] {
        guard input == .files else { return [input == .lines ? "text" : "tsv": .string(text)] }
        var result: [WatchValue] = []
        for file in files {
            let upload = uploads[file] ?? MediaIntakeUpload(api: api, roundID: round, file: file)
            uploads[file] = upload
            result.append(try await upload.readSource())
        }
        return ["sources": .array(result)]
    }

    private func confirm(_ intake: WatchValue) async {
        do {
            let plan = intake["plan"]
            try await modify("media_intake_confirm", intake: intake, fields: [
                "plan_id": .string(try plan.requiredText("id")),
                "plan_digest": .string(try plan.requiredText("digest"))
            ])
        } catch { issue = ownerIssue(error) }
    }

    private func capture(_ opened: WatchValue) async {
        loading = true
        defer { loading = false }
        do {
            let id = try opened.requiredText("id")
            let first = try await fetch(id, cursor: nil)
            guard first["revision"] == opened["revision"], first["plan_id"] == opened["plan_id"] else {
                throw WatchIssue.changed
            }
            let original = try await remaining(in: first)
            var current = first
            for start in stride(from: 0, to: original.count, by: 200) {
                try Task.checkCancellation()
                let end = min(start + 200, original.count)
                try await modify("media_intake_capture", intake: current, fields: [
                    "plan_id": .string(try current.requiredText("confirmed_plan_id")),
                    "row_ids": .array(Array(original[start..<end]))
                ])
                guard let fresh = intake, fresh["id"].string.opaqueID == id.opaqueID,
                      let revision = fresh["revision"].integer, revision > (current["revision"].integer ?? 0) else { return }
                current = fresh
            }
        } catch is CancellationError {} catch { issue = ownerIssue(error) }
    }

    private func remaining(in opened: WatchValue) async throws -> [WatchValue] {
        var page = opened
        var rows = try page.requireArray("remaining_row_ids")
        var cursors = Set<OpaqueID>()
        while let next = page["next_cursor"].string {
            try Task.checkCancellation()
            guard cursors.insert(next.opaqueID).inserted else { throw ClientError.invalidResponse }
            page = try await fetch(opened.requiredText("id"), cursor: next)
            guard page["revision"] == opened["revision"], page["plan_id"] == opened["plan_id"] else {
                throw WatchIssue.changed
            }
            rows += try page.requireArray("remaining_row_ids")
        }
        let ids = rows.compactMap { $0.string.opaqueID }
        guard ids.count == rows.count, Set(ids).count == rows.count else { throw ClientError.invalidResponse }
        return rows
    }

    private func revise(intake: WatchValue, changes: WatchValue) async {
        do { try await modify("media_intake_revise", intake: intake, fields: ["resolutions": .array([changes])]) }
        catch { issue = ownerIssue(error) }
    }

    private func modify(_ method: String, intake: WatchValue, fields: [String: WatchValue]) async throws {
        let id = try intake.requiredText("id")
        let exact = try fields.merging([
            "intake_id": .string(id), "expected_revision": .integer(intake.requiredRevision())
        ]) { _, revision in revision }
        await send(method, subject: id, fields: exact)
    }

    private func send(_ method: String, subject: String, fields: [String: WatchValue]) async {
        issue = nil
        await receive(status.send(.init(title: "Intake", method: method, subject: subject, fields: fields), using: api))
    }

    private func fetch(_ id: String, cursor: String?) async throws -> WatchValue {
        var fields: [String: WatchValue] = ["intake_id": .string(id)]
        fields["cursor"] = cursor.map(WatchValue.string)
        let data = try await api.query("media_intake_get", fields)
        guard data["id"].string.opaqueID == id.opaqueID else { throw WatchIssue.changed }
        return data
    }

    private func load(_ id: String, after cursor: String? = nil) async {
        loading = true
        defer { loading = false }
        do {
            let data = try await fetch(id, cursor: cursor)
            try Task.checkCancellation()
            try install(data, append: cursor != nil)
        } catch is CancellationError {} catch { issue = ownerIssue(error) }
    }

    private func install(_ response: WatchValue, append: Bool) throws {
        guard response["project_id"].string.opaqueID == api.project.opaqueID,
              response["round_id"].string.opaqueID == header["id"].string.opaqueID else { throw WatchIssue.changed }
        let page = try response.requireArray("rows").map { try MediaRow($0) }
        let combined = append ? rows + page : page
        guard Set(combined.map { $0.id.opaqueID }).count == combined.count,
              !append || response["revision"] == intake?["revision"] else { throw WatchIssue.changed }
        if !append { revisionID = UUID() }
        rows = combined
        intake = response
    }
}

private extension MediaIntakeView {
    func reset() {
        intake = nil
        rows = []
        uploads = [:]
        previewUploads = []
        text = ""
        files = []
        issue = nil
    }

    func receive(_ response: WatchValue?) async {
        guard let response else { return }
        do {
            try install(response, append: false)
            for upload in previewUploads { try await upload.acknowledge() }
            previewUploads = []
        } catch { issue = ownerIssue(error) }
    }
}
