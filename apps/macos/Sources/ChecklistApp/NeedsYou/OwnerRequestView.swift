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
    @State private var desk: RequestDesk
    @State private var source = NativeDraftSource()
    @State private var plan: AnswerPlan?
    private var draft: RequestDraft { desk.draft }
    private var inspected: Set<EvidenceTarget> { desk.inspected }

    init(entry: InboxEntry, client: ChecklistClient, didSend: @escaping (Bool) -> Void) {
        (self.entry, self.client, self.didSend) = (entry, client, didSend)
        _desk = State(initialValue: .of(client, RequestTarget(entry)))
    }

    private var binding: Binding<RequestDraft> {
        let snapshot = draft
        return Binding(get: { draft }, set: { source.update($0, from: snapshot, on: desk) })
    }
    @State private var issue: String?
    @State private var stayOpenNotice: String?
    @State private var unavailable = false
    @State private var busy = false
    @State private var receipt: OwnerResult?
    @State private var retiredDraft: DraftScope?
    @State private var confirmation: RequestResponse?
    @State private var showImporter = false
    @State private var panel: FileNote?

    var body: some View {
        VStack(spacing: 0) {
            ScrollView {
                VStack(alignment: .leading, spacing: Spacing.group) { stateFeedback; requestContent }
                    .ownerDetailWidth()
            }
            if let request, !request.allowed.isEmpty {
                Divider()
                OwnerRequestFooter(actions: request.allowed, unavailable: unavailable(for: request),
                                   guidance: request.guidance(draft: draft, inspected: inspected)) {
                    plan = try? desk.plan($0)
                    confirmation = plan?.response
                }
                    .disabled(!canRespond)
            }
        }
        .task { await refresh() }
        .onDisappear { desk.permission?.revoke() }
        .confirmationDialog(confirmation?.title ?? "Review request action", isPresented: Binding(
            get: { confirmation != nil }, set: { if !$0 { confirmation = nil } }
        ), presenting: confirmation) { response in
            Button(response.title, role: response == .cancel ? .destructive : nil) { Task { await submit(response) } }
        } message: { Text(confirmationText(for: $0)) }
        .fileImporter(isPresented: $showImporter, allowedContentTypes: [.data], onCompletion: importFile)
    }

    private var canRespond: Bool {
        if case .pending = receipt { return false }
        return !busy && changed == nil && !desk.changed && !desk.sending && !draft.history.unresolved
    }

    @ViewBuilder private var stateFeedback: some View {
        if let issue { OwnerIssueBanner(issue) }
        DraftWarnings(desk: desk)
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
            request: request, draft: binding, canRespond: canRespond, client: client,
            missingQuestionIDs: guidance.missingQuestionIDs, needsExplanation: guidance.needsNotCheckedReason
        ) {
            let targets = request.evidence + request.previousEvidence
            OwnerInspectionView(targets: targets, client: client, inspected: Binding(get: { inspected }, set: { desk.inspected = $0 })).id(targets)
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
        guard let panel else { return }
        self.panel = nil
        guard case .success(let url) = result else { desk.cancelFiles(panel); return }
        Task { await perform { _ = try await desk.attach(url, panel) } }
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
        let seen = draft.history.lists[id]?.version ?? 0
        ForEach(draft.files[id] ?? [], id: \.objectID.opaqueID) { file in
            HStack {
                Text(file.name)
                Button("Remove") {
                    guard let index = draft.files[id]?.firstIndex(of: file) else { return }
                    do { try desk.remove(index, in: question.id, from: source.next(), filesSeen: seen) }
                    catch { issue = ownerIssue(error) }
                }
            }
        }
        if question.allowsExplanation, draft.files[id]?.isEmpty == false {
            TextField("Attachment explanation (optional)",
                      text: Binding(get: { draft.fileNotes[id] ?? "" }, set: { binding.wrappedValue.fileNotes[id] = $0 }), axis: .vertical)
                .accessibilityLabel("Attachment explanation for \(question.prompt)").textFieldStyle(.roundedBorder)
        }
        Button(desk.attempts[id] != nil ? "Choose the same file to retry…" : "Choose and upload file…") {
            do {
                panel = try desk.beginFiles(question.id, from: source.next(), filesSeen: seen)
                showImporter = true
            } catch { issue = ownerIssue(error) }
        }.disabled(busy || changed != nil || draft.pendingFiles.contains(where: { $0.questionID.opaqueID == id }) ||
                   (draft.files[id]?.count ?? 0) >= (question.multiple ? 100 : 1))
        ForEach(draft.pendingFiles.filter { $0.questionID.opaqueID == id }, id: \.id.opaqueID) { pending in
            Button("Check upload for \(pending.file.name)") { Task { await recoverFile(pending, seen: seen) } }
                .disabled(busy || changed != nil)
        }
    }

    private func refresh() async {
        do {
            let latest = try await OwnerReadNamespace.$current.withValue(readNamespace) {
                try await OwnerRequest.read(client, entry: entry)
            }
            try Task.checkCancellation()
            try await desk.install(latest, for: client.currentScope())
            try Task.checkCancellation()
            if let request, request.draftScope != latest.draftScope {
                if retiredDraft != request.draftScope { try await desk.flush() }
                changed = latest
            } else {
                if request == nil, let prior = desk.result {
                    receipt = prior
                }
                if request?.evidence != latest.evidence { desk.inspected = [] }
                request = latest; changed = nil
                if receipt == nil, let link = try await client.featureCommand(for: latest.draftScope) {
                    let outcome = try await desk.recover(link.id, for: latest)
                    receipt = desk.result
                    if outcome?.leavesQueue == true { retiredDraft = latest.draftScope; didSend(true) }
                }
            }
            unavailable = false; issue = nil
        } catch is CancellationError { return }
        catch { presentReadFailure(error) }
    }

    private func presentReadFailure(_ error: any Error) {
        unavailable = (error as? ClientError)?.isUnavailableProjection == true
        if unavailable || WatchIssue(error) == .denied { request = nil; changed = nil; receipt = nil; desk.revoke() }
        issue = unavailable ? nil : ownerIssue(error)
    }

    private func reconcile(_ old: OwnerRequest, to current: OwnerRequest) async {
        do {
            try await desk.accept(current)
            request = current; changed = nil; issue = nil; receipt = nil
        } catch { issue = ownerIssue(error) }
    }

    private func submit(_ response: RequestResponse) async {
        guard let plan, let request, plan.response == response, canRespond else { return }
        await perform {
            let permit = try desk.reserve(plan)
            let outcome = try await desk.send(plan, permit: permit)
            await apply(outcome, response: response, request: request)
        }
    }

    private func recover(_ id: String) async {
        guard let request else { return }
        await perform {
            let outcome = try await desk.recover(id, for: request)
            await apply(outcome, response: nil, request: request)
        }
    }

    private func apply(_ outcome: RequestCommitOutcome?, response: RequestResponse?, request: OwnerRequest) async {
        receipt = desk.result
        guard let outcome else { return }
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
    func recoverFile(_ pending: AnswerFileUpload.Pending, seen: Int) async {
        let files = draft.pendingFiles.filter { $0.questionID.opaqueID == pending.questionID.opaqueID }
        guard let index = files.firstIndex(of: pending) else { return }
        await perform { _ = try await desk.checkUpload(index, in: pending.questionID, from: source.next(), filesSeen: seen) }
    }

    func perform(_ operation: () async throws -> Void) async {
        guard !busy else { return }
        busy = true; defer { busy = false }; issue = nil
        do { try await operation() } catch { issue = ownerIssue(error) }
    }
}
