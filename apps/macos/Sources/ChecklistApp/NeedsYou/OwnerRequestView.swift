import ChecklistTransport
import SwiftUI
import UniformTypeIdentifiers

struct OwnerRequestView: View {
    let entry: InboxEntry
    let client: ChecklistClient
    let didSend: () -> Void

    @State private var request: OwnerRequest?
    @State private var changed: OwnerRequest?
    @State private var draft = RequestDraft()
    @State private var inspected = Set<EvidenceTarget>()
    @State private var issue: String?
    @State private var busy = false
    @State private var receipt: OwnerResult?
    @State private var retiredDraft: DraftScope?
    @State private var confirmation: RequestResponse?
    @State private var fileQuestion: RequestFileQuestion?
    @State private var showImporter = false

    var body: some View {
        Group {
            if let request { form(request) }
            else if issue == nil { ProgressView("Opening request…") }
            if let issue { Text(issue).foregroundStyle(.secondary) }
            if let changed, let request {
                HStack {
                    Text("Form revision \(changed.record["form_revision"].integer ?? 0) is available.")
                    Button("Use current form") { Task { await reconcile(request, to: changed) } }
                }
            }
            if let receipt {
                OwnerReceiptView(result: receipt, title: "Request action") {
                    Task { await recover(receipt.id) }
                }
            }
            Button("Check for changes") { Task { await refresh() } }.disabled(busy)
        }
        .task { await refresh() }
        .task(id: draft) {
            guard let request, !request.allowed.isEmpty, !busy, retiredDraft != request.draftScope,
                  !Task.isCancelled else { return }
            do { try await save(draft, for: request) }
            catch is CancellationError { return }
            catch { issue = "Could not save this draft." }
        }
        .confirmationDialog(confirmation?.title ?? "Review request action", isPresented: Binding(
            get: { confirmation != nil }, set: { if !$0 { confirmation = nil } }
        ), presenting: confirmation) { response in
            Button(response.title, role: response == .cancel ? .destructive : nil) {
                Task { await submit(response) }
            }
        } message: { _ in
            Text(request.map { "\($0.title) · form \($0.record["form_revision"].integer ?? 0)" } ?? entry.title)
        }
        .fileImporter(isPresented: $showImporter, allowedContentTypes: [.data]) { result in
            guard let request, let fileQuestion else { return }
            if case .success(let url) = result { Task { await stage(url, request: request, question: fileQuestion) } }
        }
    }

    private func form(_ request: OwnerRequest) -> some View {
        VStack(alignment: .leading, spacing: 14) {
            Text(request.title).font(.title2)
            if let instructions = request.instructions { Text(instructions).textSelection(.enabled) }
            facts(request.record, fields: ["state", "revision", "form_revision", "form_identity", "review_request_id",
                                           "target_manifest_id", "target_attachment_id", "target_sha256"])
            if request.review != .null {
                facts(request.review["target_manifest"], fields: ["id", "sha256"])
            }
            OwnerInspectionView(targets: request.evidence, client: client, inspected: $inspected)
                .id(request.draftScope)
            if !request.allowed.isEmpty {
                ForEach(request.questions, id: \.id.opaqueID) { question in
                    let id = question.id.opaqueID
                    VStack(alignment: .leading, spacing: 5) {
                        Text(question.prompt).bold()
                        if question.type != "text" {
                            if question.multiple {
                                ForEach(question.options, id: \.id.opaqueID) { option in
                                    let optionID = option.id.opaqueID
                                    Toggle(option.title, isOn: Binding(
                                        get: { (draft.selections[id] ?? []).contains(optionID) },
                                        set: { enabled in
                                            var values = draft.selections[id] ?? []
                                            values.removeAll { $0 == optionID }
                                            if enabled { values.append(optionID) }
                                            draft.selections[id] = values
                                        }
                                    ))
                                    .toggleStyle(.checkbox)
                                }
                            } else {
                                Picker(question.prompt, selection: Binding(
                                    get: { draft.selections[id]?.first },
                                    set: { draft.selections[id] = $0.map { [$0] } ?? [] }
                                )) {
                                    Text("Choose…").tag(nil as OpaqueID?)
                                    ForEach(question.options, id: \.id.opaqueID) { Text($0.title).tag(Optional($0.id.opaqueID)) }
                                }
                                .labelsHidden()
                                .accessibilityLabel(question.prompt)
                            }
                        }
                        if question.type == "text" || question.custom {
                            TextField(question.type == "text" ? question.prompt : "Custom answer",
                                      text: Binding(get: { draft.text[id] ?? "" },
                                                    set: { draft.text[id] = $0 }), axis: .vertical)
                                .textFieldStyle(.roundedBorder)
                        }
                    }
                }
                ForEach(request.fileQuestions, id: \.id.opaqueID) { question in
                    let id = question.id.opaqueID
                    VStack(alignment: .leading) {
                        Text(question.prompt).bold()
                        if question.kind == "directory" {
                            Text("This request requires a directory. Managed uploads accept files.")
                                .foregroundStyle(.secondary)
                        } else {
                            ForEach(draft.files[id] ?? [], id: \.objectID.opaqueID) { file in
                                HStack {
                                    Text(file.name)
                                    Button("Remove") { draft.files[id]?.removeAll { $0 == file } }
                                }
                            }
                            Button("Choose and upload file…") { fileQuestion = question; showImporter = true }
                                .disabled(busy || changed != nil ||
                                          draft.pendingFiles.contains(where: { $0.questionID.opaqueID == id }) ||
                                          (draft.files[id]?.count ?? 0) >= (question.multiple ? 100 : 1))
                            ForEach(draft.pendingFiles.filter { $0.questionID.opaqueID == id }, id: \.id.opaqueID) { pending in
                                Button("Check upload for \(pending.file.name)") {
                                    Task { await recoverFile(pending, for: request) }
                                }
                                .disabled(busy || changed != nil)
                            }
                        }
                    }
                }
                TextField("Explanation or evidence notes", text: $draft.explanation, axis: .vertical)
                    .textFieldStyle(.roundedBorder)
                if draft.selections.values.joined().contains("not_checked".opaqueID) {
                    Text("Give a reason. The required check stays open.").foregroundStyle(.secondary)
                }
                ViewThatFits(in: .horizontal) {
                    HStack { actions(request) }
                    VStack(alignment: .leading) { actions(request) }
                }
                .disabled(busy || changed != nil || (receipt.map { if case .pending = $0 { true } else { false } } ?? false))
            }
            let prior = request.record["responses"].array.filter { $0["id"].string != nil }
            if !prior.isEmpty {
                Text("Prior responses").font(.headline)
                ForEach(Array(prior.enumerated()), id: \.offset) { _, response in
                    facts(response, fields: ["action", "complete", "explanation", "created_at", "form_revision"])
                    ForEach(Array(response["answers"].array.enumerated()), id: \.offset) { _, answer in
                        facts(answer, fields: ["question_id", "text", "result", "custom_text"])
                    }
                }
            }
        }
    }

    @ViewBuilder private func actions(_ request: OwnerRequest) -> some View {
        ForEach(request.allowed, id: \.self) { action in
            Button(action.title) { confirmation = action }
        }
    }

    private func save(_ draft: RequestDraft, for request: OwnerRequest) async throws {
        try await client.saveDraft(JSONEncoder().encode(draft), target: request.draftScope)
    }

    @MainActor private func refresh() async {
        do {
            let latest = try await OwnerRequest.read(client, entry: entry)
            if let request, request.draftScope != latest.draftScope {
                if retiredDraft != request.draftScope { try await save(draft, for: request) }
                changed = latest
            } else {
                if request == nil, let content = try await client.draft(for: latest.draftScope) {
                    draft = try JSONDecoder().decode(RequestDraft.self, from: content)
                }
                if request?.evidence != latest.evidence { inspected = [] }
                request = latest
                changed = nil
                if receipt == nil, let link = try await client.featureCommand(for: latest.draftScope) {
                    let result = try await OwnerResult.recoverFeature(link.id, target: latest.draftScope, using: client)
                    receipt = result
                    if try await latest.consume(result, using: client) { retiredDraft = latest.draftScope }
                }
            }
            issue = nil
        } catch is CancellationError { return }
        catch { issue = ownerIssue(error) }
    }

    @MainActor private func reconcile(_ old: OwnerRequest, to current: OwnerRequest) async {
        do {
            try await save(draft, for: old)
            let replacement: RequestDraft
            if let saved = try await client.draft(for: current.draftScope) {
                replacement = try JSONDecoder().decode(RequestDraft.self, from: saved)
            } else {
                replacement = draft.reconciled(from: old, to: current)
            }
            var reset = replacement
            reset.selections = [:]
            reset.files = [:]
            reset.pendingFiles = []
            try await save(reset, for: current)
            request = current
            draft = reset
            inspected = []
            changed = nil
            issue = nil
        } catch { issue = ownerIssue(error) }
    }

    @MainActor private func submit(_ response: RequestResponse) async {
        guard let request, !busy, changed == nil else { return }
        busy = true
        defer { busy = false }
        do {
            issue = nil
            try await save(draft, for: request)
            let action = try request.action(response, draft: draft, inspected: inspected, client: client)
            let result = try await action.send(using: client, scope: client.currentScope(), feature: .init(scope: request.draftScope))
            receipt = result
            if case .committed = result {
                if try await request.consume(result, using: client) { retiredDraft = request.draftScope }
                didSend()
                await refresh()
            }
        } catch { issue = ownerIssue(error) }
    }

    @MainActor private func recover(_ id: String) async {
        guard let request, !busy else { return }
        busy = true
        defer { busy = false }
        do {
            issue = nil
            let result = try await OwnerResult.recoverFeature(id, target: request.draftScope, using: client)
            receipt = result
            if case .committed = result {
                if try await request.consume(result, using: client) { retiredDraft = request.draftScope }
                didSend()
                await refresh()
            }
        } catch { issue = ownerIssue(error) }
    }

    @MainActor private func stage(_ url: URL, request: OwnerRequest, question: RequestFileQuestion) async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        do {
            issue = nil
            let result = try await AnswerFileUpload(request: request, question: question, client: client).stage(url)
            guard self.request?.draftScope == request.draftScope else { throw WatchIssue.changed }
            switch result {
            case .uploaded(let file): add(file, to: question.id)
            case .pending(let pending): draft.pendingFiles.append(pending)
            }
            try await save(draft, for: request)
        } catch { issue = ownerIssue(error) }
    }

    @MainActor private func recoverFile(_ pending: AnswerFileUpload.Pending, for request: OwnerRequest) async {
        guard !busy, changed == nil else { return }
        busy = true
        defer { busy = false }
        do {
            issue = nil
            guard let uploaded = try await pending.recover(using: client, request: request) else {
                issue = "The upload is still pending."
                return
            }
            add(uploaded, to: pending.questionID)
            draft.pendingFiles.removeAll { $0.id.opaqueID == pending.id.opaqueID }
            try await save(draft, for: request)
        } catch { issue = ownerIssue(error) }
    }

    private func add(_ file: AnswerFile, to questionID: String) {
        var files = draft.files[questionID.opaqueID] ?? []
        if !files.contains(file) { files.append(file) }
        draft.files[questionID.opaqueID] = files
    }
}

struct OwnerReceiptView: View {
    let result: OwnerResult
    let title: String
    var recover: (() -> Void)?

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            switch result {
            case .pending(let id):
                Text("\(title) pending · \(id)").textSelection(.enabled)
                if let recover { Button("Check receipt", action: recover) }
            case .committed(let id, let data):
                Text("\(title) recorded · \(id)").textSelection(.enabled)
                let rows = OwnerDelivery.rows(data)
                ForEach(rows) { row in Text("\(row.name) · \(row.title)") }
                if data["continuation_delivery"].string == "available_for_current_handlers_or_next_pickup" ||
                    data["pickup_pending"].bool == true {
                    Text("Saved for pickup").foregroundStyle(.secondary)
                }
            }
        }
    }
}
