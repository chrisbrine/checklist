import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI
import UniformTypeIdentifiers

struct OwnerRequestView: View {
    @Environment(\.ownerInboxReadNamespace) private var readNamespace
    let entry: InboxEntry
    let client: ChecklistClient
    let didSend: (Bool) -> Void

    @State private var request: OwnerRequest?
    @State private var changed: OwnerRequest?
    @State private var draft = RequestDraft()
    @State private var inspected = Set<EvidenceTarget>()
    @State private var issue: String?
    @State private var stayOpenNotice: String?
    @State private var unavailable = false
    @State private var busy = false
    @State private var receipt: OwnerResult?
    @State private var retiredDraft: DraftScope?
    @State private var confirmation: RequestResponse?
    @State private var fileQuestion: RequestFileQuestion?
    @State private var showImporter = false
    @State private var failedUploads: [OpaqueID: AnswerFileUpload] = [:]

    var body: some View {
        VStack(spacing: 0) {
            ScrollView {
                VStack(alignment: .leading, spacing: Spacing.group) { stateFeedback; requestContent }
                    .ownerDetailWidth()
            }
            if let request, !request.allowed.isEmpty {
                Divider()
                OwnerRequestFooter(actions: request.allowed, unavailable: unavailable(for: request),
                                   guidance: request.guidance(draft: draft, inspected: inspected)) { confirmation = $0 }
                    .disabled(!canRespond)
            }
        }
        .task { await refresh() }
        .task(id: draft) { await autosaveDraft() }
        .confirmationDialog(confirmation?.title ?? "Review request action", isPresented: Binding(
            get: { confirmation != nil }, set: { if !$0 { confirmation = nil } }
        ), presenting: confirmation) { response in
            Button(response.title, role: response == .cancel ? .destructive : nil) { Task { await submit(response) } }
        } message: { Text(confirmationText(for: $0)) }
        .fileImporter(isPresented: $showImporter, allowedContentTypes: [.data], onCompletion: importFile)
    }

    private var canRespond: Bool {
        if case .pending = receipt { return false }
        return !busy && changed == nil
    }

    @ViewBuilder private var stateFeedback: some View {
        if let issue { OwnerIssueBanner(issue) }
        if let changed, let request {
            OwnerIssueBanner("Form revision \(changed.record["form_revision"].integer ?? 0) is available. Review it before responding.")
            Button("Use current form") { Task { await reconcile(request, to: changed) } }.disabled(busy)
        }
        if let receipt { OwnerReceiptView(result: receipt, title: "Request action") { Task { await recover(receipt.id) } } }
        if let stayOpenNotice { OwnerStayOpenBanner(stayOpenNotice) }
        if busy { ProgressView("Working…") }
    }

    @ViewBuilder private var requestContent: some View {
        if let request { form(request) }
        else if unavailable { Text("No request available").foregroundStyle(.secondary) }
        else if issue == nil { ProgressView("Opening request…") }
        Button("Check for changes") { Task { await refresh() } }.disabled(busy)
    }

    private func confirmationText(for response: RequestResponse) -> String {
        guard let request else { return entry.title }
        return request.guidance(draft: draft, inspected: inspected).confirmationMessage(
            for: response, title: request.title, formRevision: request.record["form_revision"].integer ?? 0
        )
    }

    private func form(_ request: OwnerRequest) -> some View {
        let guidance = request.guidance(draft: draft, inspected: inspected)
        return OwnerRequestForm(
            request: request, draft: $draft, canRespond: canRespond, client: client,
            missingQuestionIDs: guidance.missingQuestionIDs, needsExplanation: guidance.needsNotCheckedReason
        ) {
            let targets = request.evidence + request.previousEvidence
            OwnerInspectionView(targets: targets, client: client, inspected: $inspected).id(targets)
            ForEach(Array(request.unretainedEvidence.enumerated()), id: \.offset) { _, row in OwnerUnretainedFileRow(record: row) }
        } attachments: {
            ForEach(request.fileQuestions, id: \.id.opaqueID) { question in
                fileFields(question, for: request, missing: guidance.missingFileIDs.contains(question.id.opaqueID))
            }
        }
    }

    private func unavailable(for request: OwnerRequest) -> Set<RequestResponse> {
        Set(request.allowed.filter { (try? request.action($0, draft: draft, inspected: inspected, client: client)) == nil })
    }

    private func importFile(_ result: Result<URL, any Error>) {
        guard let request, let fileQuestion, case .success(let url) = result else { return }
        Task { await stage(url, request: request, question: fileQuestion) }
    }

    private func fileFields(_ question: RequestFileQuestion, for request: OwnerRequest, missing: Bool) -> some View {
        OwnerDetailSection(title: question.prompt + (question.required ? " *" : "")) {
            if missing { OwnerRequiredLabel("Required — attach a file to enable Send answer.") }
            if question.kind == "directory" {
                Text("This request requires a directory. Managed uploads accept files.").foregroundStyle(.secondary)
            } else { fileUploads(question, for: request) }
        }
    }

    @ViewBuilder private func fileUploads(_ question: RequestFileQuestion, for request: OwnerRequest) -> some View {
        let id = question.id.opaqueID
        ForEach(draft.files[id] ?? [], id: \.objectID.opaqueID) { file in
            HStack {
                Text(file.name)
                Button("Remove") {
                    draft.files[id]?.removeAll { $0 == file }
                    if draft.files[id]?.isEmpty == true { draft.fileNotes[id] = nil }
                }
            }
        }
        if question.allowsExplanation, draft.files[id]?.isEmpty == false {
            TextField("Attachment explanation (optional)",
                      text: Binding(get: { draft.fileNotes[id] ?? "" }, set: { draft.fileNotes[id] = $0 }), axis: .vertical)
                .accessibilityLabel("Attachment explanation for \(question.prompt)").textFieldStyle(.roundedBorder)
        }
        Button(failedUploads[id] != nil ? "Choose the same file to retry…" : "Choose and upload file…") {
            fileQuestion = question; showImporter = true
        }.disabled(busy || changed != nil || draft.pendingFiles.contains(where: { $0.questionID.opaqueID == id }) ||
                   (draft.files[id]?.count ?? 0) >= (question.multiple ? 100 : 1))
        ForEach(draft.pendingFiles.filter { $0.questionID.opaqueID == id }, id: \.id.opaqueID) { pending in
            Button("Check upload for \(pending.file.name)") { Task { await recoverFile(pending, for: request) } }
                .disabled(busy || changed != nil)
        }
    }

    private func autosaveDraft() async {
        guard let request, !request.allowed.isEmpty, canRespond, retiredDraft != request.draftScope, !Task.isCancelled else { return }
        do { try await request.persistDraft(draft, using: client) }
        catch is CancellationError { return }
        catch { issue = "Could not save this draft." }
    }

    private func refresh() async {
        do {
            let latest = try await OwnerReadNamespace.$current.withValue(readNamespace) {
                try await OwnerRequest.read(client, entry: entry)
            }
            try Task.checkCancellation()
            if let request, request.draftScope != latest.draftScope {
                if retiredDraft != request.draftScope { try await request.persistDraft(draft, using: client) }
                changed = latest
            } else {
                if request == nil, let content = try await client.draft(for: latest.draftScope) {
                    draft = try JSONDecoder().decode(RequestDraft.self, from: content)
                }
                if request?.evidence != latest.evidence { inspected = [] }
                request = latest; changed = nil
                if receipt == nil, let link = try await client.featureCommand(for: latest.draftScope) {
                    let result = try await OwnerResult.recoverFeature(link.id, target: latest.draftScope, using: client)
                    receipt = result
                    if try await applyRecovered(result, for: latest) { retiredDraft = latest.draftScope }
                }
            }
            unavailable = false; issue = nil
        } catch is CancellationError { return }
        catch { presentReadFailure(error) }
    }

    private func applyRecovered(_ result: OwnerResult, for latest: OwnerRequest) async throws -> Bool {
        guard case .committed = result else { return false }
        let (outcome, nextDraft) = try await latest.finishCommitted(result, response: nil, draft: draft, using: client)
        draft = nextDraft
        if outcome.leavesQueue { didSend(true) }
        return outcome.resolved
    }

    private func presentReadFailure(_ error: any Error) {
        unavailable = (error as? ClientError)?.isUnavailableProjection == true
        if unavailable || WatchIssue(error) == .denied { request = nil; changed = nil; receipt = nil; inspected = [] }
        issue = unavailable ? nil : ownerIssue(error)
    }

    private func reconcile(_ old: OwnerRequest, to current: OwnerRequest) async {
        do {
            if retiredDraft != old.draftScope { try await old.persistDraft(draft, using: client) }
            let replacement = try await client.draft(for: current.draftScope).map {
                try JSONDecoder().decode(RequestDraft.self, from: $0)
            } ?? draft.reconciled(from: old, to: current)
            try await current.persistDraft(replacement, using: client)
            request = current; draft = replacement; failedUploads.removeAll(); inspected = []; changed = nil; issue = nil
        } catch { issue = ownerIssue(error) }
    }

    private func submit(_ response: RequestResponse) async {
        guard let request, changed == nil else { return }
        await perform {
            stayOpenNotice = nil
            try await request.persistDraft(draft, using: client)
            let action = try request.action(response, draft: draft, inspected: inspected, client: client)
            let result = try await action.send(using: client, scope: client.currentScope(), feature: .init(scope: request.draftScope))
            try await apply(result, response: response, request: request)
        }
    }

    private func recover(_ id: String) async {
        guard let request else { return }
        await perform {
            let result = try await OwnerResult.recoverFeature(id, target: request.draftScope, using: client)
            try await apply(result, response: nil, request: request)
        }
    }

    private func apply(_ result: OwnerResult, response: RequestResponse?, request: OwnerRequest) async throws {
        receipt = result
        guard case .committed = result else { return }
        let (outcome, nextDraft) = try await request.finishCommitted(result, response: response, draft: draft, using: client)
        draft = nextDraft
        if outcome.resolved { retiredDraft = request.draftScope }
        if outcome.leavesQueue { stayOpenNotice = nil; didSend(true); return }
        didSend(false)
        await refresh()
        if outcome.clearedDraft {
            stayOpenNotice = (self.request ?? request).guidance(draft: draft, inspected: inspected).stayOpenMessage(after: response)
        }
    }
}

private extension OwnerRequestView {
    func stage(_ url: URL, request: OwnerRequest, question: RequestFileQuestion) async {
        await perform {
            let key = question.id.opaqueID
            let retry = failedUploads[key].flatMap { $0.file == url && $0.request.fence == request.fence ? $0 : nil }
            let attempt = retry ?? AnswerFileUpload(file: url, request: request, question: question, client: client)
            failedUploads[key] = attempt
            let result = try await attempt.stage()
            failedUploads[key] = nil
            guard self.request?.draftScope == request.draftScope else { throw WatchIssue.changed }
            switch result {
            case .uploaded(let file): add(file, to: question.id)
            case .pending(let pending): draft.pendingFiles.append(pending)
            }
            try await request.persistDraft(draft, using: client)
        }
    }

    func recoverFile(_ pending: AnswerFileUpload.Pending, for request: OwnerRequest) async {
        guard changed == nil else { return }
        await perform {
            guard let uploaded = try await pending.recover(using: client, request: request) else {
                issue = "The upload is still pending."; return
            }
            add(uploaded, to: pending.questionID)
            draft.pendingFiles.removeAll { $0.id.opaqueID == pending.id.opaqueID }
            try await request.persistDraft(draft, using: client)
        }
    }

    func perform(_ operation: () async throws -> Void) async {
        guard !busy else { return }
        busy = true; defer { busy = false }; issue = nil
        do { try await operation() } catch { issue = ownerIssue(error) }
    }

    func add(_ file: AnswerFile, to questionID: String) {
        var files = draft.files[questionID.opaqueID] ?? []
        if !files.contains(file) { files.append(file) }
        draft.files[questionID.opaqueID] = files
    }
}
