import AppKit
import ChecklistFileReferences
import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct OwnerRequestView: View {
    @Environment(\.ownerInboxReadNamespace) private var readNamespace
    let entry: InboxEntry
    let client: ChecklistClient
    let didSend: (Bool) -> Void
    let openProject: () -> Void
    let move: (Int) -> Void

    @State private var request: OwnerRequest?
    @State private var changed: OwnerRequest?
    @State private var desk: RequestDesk
    @State private var source = NativeDraftSource()
    @State private var session: AnswerSession
    private var draft: RequestDraft { desk.draft }
    private var inspected: Set<EvidenceTarget> { desk.inspected }

    init(entry: InboxEntry, client: ChecklistClient, openProject: @escaping () -> Void = {},
         move: @escaping (Int) -> Void = { _ in }, didSend: @escaping (Bool) -> Void) {
        (self.openProject, self.move) = (openProject, move)
        (self.entry, self.client, self.didSend) = (entry, client, didSend)
        let desk = RequestDesk.of(client, RequestTarget(entry))
        _desk = State(initialValue: desk)
        _session = State(initialValue: AnswerSession(desk: desk))
    }

    private var binding: Binding<RequestDraft> {
        let snapshot = source.displayed(draft, form: request)
        return Binding(get: { source.displayed(draft, form: request) }, set: { source.update($0, from: snapshot, on: desk) })
    }
    @State private var issue: String?
    @State private var stayOpenNotice: String?
    @State private var unavailable = false
    @State private var busy = false
    @State private var receipt: OwnerResult?
    @State private var comparing: Int?

    var body: some View {
        VStack(spacing: 0) {
            ScrollViewReader { proxy in
                details.onAppear { connect(proxy) }
            }
            Divider()
            AnswerStrip(session: session)
        }
        .task {
            session.didSend = handleAnswer
            session.openProject = openProject
            session.move = move
            await refresh()
        }
        .onChange(of: desk.request?.draftScope) { _, _ in
            comparing = nil
            request = desk.request
            changed = desk.replacement
        }
        .onDisappear { desk.permission?.revoke() }
    }

    private func connect(_ proxy: ScrollViewProxy) {
        session.showField = { proxy.scrollTo($0.opaqueID, anchor: .center) }
    }

    private var details: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: Spacing.group) { stateFeedback; requestContent }.ownerDetailWidth()
        }
    }

    private func handleAnswer(_ leaves: Bool) {
        receipt = desk.result
        didSend(leaves)
        if !leaves { Task { await refresh() } }
    }

    private var canRespond: Bool {
        if case .pending = receipt { return false }
        return !busy && changed == nil && !desk.changed && !desk.sending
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
        else if !unavailable && issue == nil { ProgressView("Opening request…") }
        Button("Check for changes") { Task { await refresh() } }.disabled(busy)
    }

    private func form(_ request: OwnerRequest) -> some View {
        let guidance = request.guidance(draft: draft, inspected: inspected)
        return OwnerRequestForm(
            request: request, draft: binding, canRespond: canRespond, client: client,
            missingQuestionIDs: guidance.missingQuestionIDs, needsExplanation: guidance.needsNotCheckedReason
        ) {
            let targets = request.evidence + request.previousEvidence
            ForEach(Array(targets.enumerated()), id: \.offset) { index, target in
                inspection(target, index: index, compare: targets.count > 1)
            }
            ForEach(Array(request.unretainedEvidence.enumerated()), id: \.offset) { _, row in OwnerUnretainedFileRow(record: row) }
        } attachments: {
            ForEach(request.fileQuestions, id: \.id.opaqueID) { question in
                fileFields(question, for: request, missing: guidance.missingFileIDs.contains(question.id.opaqueID))
                    .id(question.id.opaqueID)
            }
        }
    }

    private func inspection(_ target: EvidenceTarget, index: Int, compare: Bool) -> some View {
        HStack {
            Button((inspected.contains(target) ? "Looked at · " : "Look at ") + target.name.stripText) {
                desk.look(at: [index])
            }
            if compare { Button(comparing == index ? "Cancel comparison" : "Compare") { self.compare(index) } }
        }
    }

    private func compare(_ index: Int) {
        if let first = comparing {
            comparing = nil
            if first != index { desk.look(at: [first, index]) }
        } else { comparing = index }
    }

    private func fileFields(_ question: RequestFileQuestion, for request: OwnerRequest, missing: Bool) -> some View {
        OwnerDetailSection(title: question.prompt + (question.required ? " *" : "")) {
            if missing {
                let message = question.kind == "directory"
                    ? "Required — choose a folder to enable Send answer."
                    : "Required — attach a file to enable Send answer."
                OwnerRequiredLabel(message)
            }
            fileUploads(question, for: request)
        }
    }

    @ViewBuilder private func fileUploads(_ question: RequestFileQuestion, for request: OwnerRequest) -> some View {
        let id = question.id.opaqueID
        let seen = draft.history.lists[id]?.version ?? 0
        ForEach(draft.files[id] ?? [], id: \.uniqueKey) { file in
            fileRow(file, in: question, seen: seen)
        }
        if question.allowsExplanation, draft.files[id]?.isEmpty == false {
            TextField("Attachment explanation (optional)",
                      text: Binding(get: { draft.fileNotes[id] ?? "" }, set: { binding.wrappedValue.fileNotes[id] = $0 }), axis: .vertical)
                .accessibilityLabel("Attachment explanation for \(question.prompt)").textFieldStyle(.roundedBorder)
        }
        Button(chooseButtonTitle(for: question, id: id)) { chooseFile(for: question, seen: seen) }
            .disabled(busy || changed != nil || draft.pendingFiles.contains(where: { $0.questionID.opaqueID == id }) ||
                      (draft.files[id]?.count ?? 0) >= (question.multiple ? 100 : 1))
        ForEach(draft.pendingFiles.filter { $0.questionID.opaqueID == id }, id: \.id.opaqueID) { pending in
            Button("Check upload for \(pending.file.name)") { Task { await recoverFile(pending, seen: seen) } }
                .disabled(busy || changed != nil)
        }
    }

    private func chooseButtonTitle(for question: RequestFileQuestion, id: OpaqueID) -> String {
        if question.kind == "directory" { return "Choose folder on this Mac…" }
        return desk.attempts[id] != nil ? "Choose the same file to retry…" : "Choose file…"
    }

    private func fileRow(_ file: AnswerFile, in question: RequestFileQuestion, seen: Int) -> some View {
        HStack {
            Text(file.name)
            if let ref = file.reference {
                Text("stays on this Mac").foregroundStyle(.secondary)
                Button(ref.kind == .directory ? "Find the folder again…" : "Find the file again…") {
                    relinkReference(file, in: question, seen: seen)
                }.disabled(busy || changed != nil)
            }
            Button("Remove") {
                guard let index = draft.files[question.id.opaqueID]?.firstIndex(of: file) else { return }
                do { try desk.remove(index, in: question.id, from: source.next(), filesSeen: seen) }
                catch { issue = answerIssue(error) }
            }
        }
    }

    private func chooseFile(for question: RequestFileQuestion, seen: Int) {
        do {
            let panel = try desk.beginFiles(question.id, from: source.next(), filesSeen: seen)
            let policy = desk.fileChoicePolicy(for: question.id) ?? FileChoicePolicy(questionKind: question.kind)
            Task {
                guard let choice = await FileChoicePanel.choose(policy: policy, window: NSApp.keyWindow) else {
                    desk.cancelFiles(panel); return
                }
                guard !busy else { desk.cancelFiles(panel); return }
                await perform { _ = try await desk.attach(choice, panel) }
            }
        } catch { issue = answerIssue(error) }
    }

    private func relinkReference(_ file: AnswerFile, in question: RequestFileQuestion, seen: Int) {
        guard let ref = file.reference, let index = draft.files[question.id.opaqueID]?.firstIndex(of: file) else { return }
        Task {
            guard let url = await FileChoicePanel.relink(name: ref.name, kind: ref.kind, window: NSApp.keyWindow) else { return }
            await perform { _ = try await desk.relink(.init(fileIndex: index, field: question.id, targetURL: url, source: source.next(), filesSeen: seen)) }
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
                if desk.state == .held { try? await desk.flush() }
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
                    if outcome?.leavesQueue == true { didSend(true) }
                }
            }
            unavailable = false; issue = nil
        } catch is CancellationError { return }
        catch { presentReadFailure(error) }
    }

    private func presentReadFailure(_ error: any Error) {
        unavailable = (error as? ClientError)?.isUnavailableProjection == true
        desk.readFailed(error)
        if unavailable || desk.request == nil { request = nil; changed = nil; receipt = nil }
        issue = unavailable ? nil : answerIssue(error)
    }

    private func reconcile(_ old: OwnerRequest, to current: OwnerRequest) async {
        do {
            try await desk.accept(current)
            request = current; changed = nil; issue = nil; receipt = nil
        } catch { issue = desk.problem ?? answerIssue(error) }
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
        do { try await operation() } catch { issue = answerIssue(error) }
    }
}
