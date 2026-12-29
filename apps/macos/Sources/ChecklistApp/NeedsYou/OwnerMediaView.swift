import ChecklistStyle
import ChecklistTransport
import SwiftUI

package struct OwnerMediaView: View {
    @Environment(\.ownerInboxReadNamespace) private var readNamespace
    @Environment(\.takePage) private var page
    let entry: InboxEntry
    let client: ChecklistClient
    let didSend: () -> Void
    @StateObject private var deskBox: RetainedState<MediaRoundDesk>
    @State private var watched = MediaWatched()
    @State private var disposition: String
    @State private var preview: MediaPublication?
    @State private var publicationConfirmation: MediaPublicationConfirmation?
    @State private var publication: OwnerResult?
    @State private var contextApproval: OwnerResult?
    @State private var contextConfirmation: MediaContextConfirmation?
    @State private var canRetryContext = false
    @State private var contextNotice: String?
    @State private var reconciliationReason = ""
    @State private var busy = false
    @State private var issue: String?

    package init(entry: InboxEntry, client: ChecklistClient, didSend: @escaping () -> Void, preferredDisposition: String = "") {
        (self.entry, self.client, self.didSend) = (entry, client, didSend)
        _deskBox = StateObject(wrappedValue: RetainedState(.of(client, .init(entry.id.project ?? "", entry.record["round_id"].string ?? ""))))
        _disposition = State(initialValue: preferredDisposition)
    }

    private var desk: MediaRoundDesk { deskBox.value }
    /// What the views of this item share. The desk of the round keeps it.
    private var state: MediaCardState { desk.state(entry) }

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            ForEach(reasons, id: \.self) { OwnerIssueBanner($0) }
            if let page, let review = state.review { card(review, on: page) }
            else if let review = state.review { detail(review) }
            else if reasons.isEmpty, state.decision.result == nil { ProgressView("Opening review…") }
            receipts
            if page == nil || state.review == nil {
                Button("Refresh review") { press { await refresh(useCurrentTarget: true) } }.disabled(isBusy)
                OwnerStepHint(text: isBusy && state.review != nil ? "Working. The buttons return when this step ends." : nil)
            }
        }
        .onAppear { desk.open(state, isCard: page != nil) }
        .onDisappear { desk.close(state, isCard: page != nil, didSend: didSend) }
        .task { await refresh() }
        .onChange(of: state.chances) { if page == nil { Task { await refresh() } } }
        .onChange(of: state.changes) { didSend() }
        .onChange(of: state.review?.version) { old, _ in
            if old != nil { (preview, disposition) = (nil, "") }
            syncRetryContext()
        }
        .onChange(of: contextConfirmation) { _, _ in syncRetryContext() }
    }

    private var isBusy: Bool { busy || state.isBusy }
    private var reasons: [String] { [issue].compactMap { $0 } + state.problems }

    /// A card shows the recorded decision itself, so there only an open one needs its receipt.
    private var receipts: some View {
        MediaReceipts(notice: contextNotice, context: contextApproval, publication: publication,
                      decision: page == nil || state.decision.isUnknown ? state.decision.result : nil, busy: isBusy,
                      acknowledge: state.decision.isReceipt ? { press { await desk.settle(state) } } : nil,
                      refresh: { press {
                          await refresh()
                          if page != nil { desk.need(state) }
                      } })
    }

    /// A new step takes the reason of the last one away.
    private func press(_ step: @escaping @MainActor () async -> Void) {
        (issue, state.issue) = (nil, nil)
        Task { await step() }
    }

    private func inspected(_ review: MediaReview) -> Binding<Set<MediaOriginal>> {
        Binding { watched.originals(of: review) } set: { watched = .init(originals: $0, of: review) }
    }

    /// The review as a card of the round page.
    private func card(_ review: MediaReview, on page: TakePage) -> some View {
        MediaDecisionCard(desk: desk, state: state, review: review, client: client, page: page, inspected: inspected(review)) { detail(review) }
    }

    private func detail(_ review: MediaReview) -> some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            if page == nil {
                MediaReviewSummary(review: review, title: entry.title)
                OwnerInspectionView(targets: review.evidence.filter(\.canInspect), client: client, inspected: inspected(review),
                                    openingInspects: true)
                    .id(review.evidence)
            }
            if review.state == "draft" {
                draftActions(review)
            } else if case .unknown(let sent) = state.decision, let choice = sent.choice {
                Text(MediaDecisionStep.title(choice.disposition))
                if !choice.note.isEmpty { Text(choice.note) }
                if let winner = choice.winner { Text(winner) }
                OwnerStepButton("Retry original decision",
                                blocked: MediaDecisionStep.decision(review, inspected: watched.originals(of: review), choice: choice)) {
                    press { await desk.retry(on: review, watched.originals(of: review), in: state) }
                }
            } else if case .none = state.decision, page == nil {
                MediaDecisionForm(review: review, inspected: watched.originals(of: review), disposition: $disposition,
                                  note: Binding { state.note.own } set: { desk.typeOwn($0, in: state) },
                                  winner: Binding { state.pick.own } set: { desk.chooseOwn($0, in: state) },
                                  choices: state.choices(for: review)) { choice in
                    press { await desk.decide(choice, on: review, watched.originals(of: review), in: state) }
                }
            }
        }
        .disabled(isBusy)
    }

    @ViewBuilder private func draftActions(_ review: MediaReview) -> some View {
        if case .pending(let id) = contextApproval, review.needsProjectContext || review.hasContextAttention {
            retryContext(review, id: id)
        } else if review.needsProjectContext {
            mediaContextFacts(.approve, review: review)
            Button("Approve this context") {
                Task { await changeContext(.approve, review: review) }
            }
        } else if review.hasContextAttention {
            mediaContextFacts(.reconcile, review: review)
            TextField("Reason for applying these changes", text: $reconciliationReason).textFieldStyle(.roundedBorder)
            OwnerStepButton("Apply these context changes", blocked: MediaDecisionStep.reason(reconciliationReason)) {
                Task { await changeContext(.reconcile, review: review) }
            }
        } else if publication == nil {
            publicationPreview(review)
        } else if case .pending(let id) = publication, let confirmation = publicationConfirmation,
                  confirmation.item.opaqueID == entry.id.id.opaqueID {
            OwnerStepButton("Retry original publication", blocked: MediaDecisionStep.inspection(review, inspected: watched.originals(of: review))) {
                Task { await publish(review: review, retry: id) }
            }
        }
    }

    @ViewBuilder private func retryContext(_ review: MediaReview, id: String) -> some View {
        if let saved = contextConfirmation {
            if canRetryContext {
                mediaContextFacts(saved.kind, review: review)
                if let reason = saved.reason { Text(reason) }
                Button("Retry original context action") { Task { await changeContext(saved.kind, review: review, retry: id) } }
            } else {
                Text("The context changed after this action was confirmed.").foregroundStyle(.secondary)
            }
        } else {
            let kind: MediaContextConfirmation.Action = review.needsProjectContext ? .approve : .reconcile
            mediaContextFacts(kind, review: review)
            if kind == .reconcile { TextField("Original reason", text: $reconciliationReason).textFieldStyle(.roundedBorder) }
            OwnerStepButton("Retry original context action", blocked: kind == .reconcile ? MediaDecisionStep.reason(reconciliationReason) : nil) {
                Task { await changeContext(kind, review: review, retry: id) }
            }
        }
    }

    private func syncRetryContext() {
        guard let saved = contextConfirmation, let review = state.review else { canRetryContext = false; return }
        canRetryContext = (try? saved.action(review: review, client: client)) != nil
    }

    @ViewBuilder private func publicationPreview(_ review: MediaReview) -> some View {
        let blocked = MediaDecisionStep.inspection(review, inspected: watched.originals(of: review))
        OwnerStepButton("Preview ready items", blocked: blocked) { Task { await prepare(review) } }
        if let preview {
            Text("Ready items in \(review.round.text("title") ?? review.roundID)").font(.headline)
            MediaReadyItems(items: preview.items, decided: entry.id.id)
            OwnerStepButton("Publish these ready items", blocked: blocked) { Task { await publish(preview, review: review) } }
        }
    }

    private func inspection(_ review: MediaReview) -> MediaInspection? {
        review.inspection.flatMap { Set($0.evidence).isSubset(of: watched.originals(of: review)) ? $0 : nil }
    }

    @MainActor private func run(repeatsEndedReads: Bool = false, _ perform: () async throws -> Void) async {
        guard !busy else { return }
        (busy, issue) = (true, nil)
        defer { busy = false }
        for namespace in sequence(first: readNamespace, next: { _ in .some(UUID().uuidString) }) {
            do { return try await OwnerReadNamespace.$current.withValue(namespace) { try await perform() } }
            catch is CancellationError where repeatsEndedReads && !Task.isCancelled { continue }
            catch { issue = error is CancellationError ? nil : ownerIssue(error); return }
        }
    }

    /// The steps of a round in preparation belong to this view. The desk reads the rest.
    /// A receipt comes first: a form shows it alone, until the owner has seen it.
    @MainActor private func refresh(useCurrentTarget: Bool = false) async {
        await run(repeatsEndedReads: true) {
            if page == nil, try await desk.recover(state) { return }
            if let context = try await recoverContext() {
                try await desk.show(context, in: state)
                syncRetryContext()
                if context.needsProjectContext || context.hasContextAttention { return }
            }
            if try await recoverPublication(useCurrentTarget: useCurrentTarget) { return }
            if page == nil { try await desk.load(state, listed: !useCurrentTarget && contextApproval == nil) }
            else if useCurrentTarget { desk.need(state) }
        }
    }

    @MainActor private func recoverContext() async throws -> MediaReview? {
        let contextScope = MediaFeature.context.scope(for: entry)
            if let saved = try await client.featureCommand(for: contextScope) {
            let receipt = try await client.recoverCommand(saved.id)
            if let receipt, receipt.terminal {
                contextApproval = try await OwnerResult.observe(receipt, feature: contextScope, using: client)
            } else {
                contextApproval = .pending(saved.id)
                contextConfirmation = try saved.content.map { try JSONDecoder().decode(MediaContextConfirmation.self, from: $0) }
                let current = try await MediaReview.read(client, entry: entry, checkListedTarget: false)
                try await recoverMissingContext(receipt, commandID: saved.id, review: current)
                if contextApproval == nil || contextApproval?.isPending == true { return current }
            }
            if case .committed = contextApproval {
                try await client.retireFeature(contextScope, commandID: saved.id); contextConfirmation = nil
            }
        } else if contextApproval?.isPending == true {
            (contextApproval, contextConfirmation) = (nil, nil)
        }
        return nil
    }

    @MainActor private func recoverMissingContext(_ receipt: CommandReceipt?, commandID: String, review current: MediaReview) async throws {
        guard receipt == nil, let confirmation = contextConfirmation else { return }
        contextApproval = try await confirmation.recoverMissingReceipt(commandID, review: current, using: client)
        if contextApproval == nil {
            (contextConfirmation, reconciliationReason) = (nil, "")
            contextNotice = "The earlier context action did not reach the server."
        }
    }

    @MainActor private func recoverPublication(useCurrentTarget: Bool) async throws -> Bool {
        let publicationScope = MediaFeature.publication.scope(for: entry)
        if let saved = try await client.featureCommand(for: publicationScope) {
            let result = try await OwnerResult.recoverFeature(saved.id, target: publicationScope, using: client)
            publication = result
            guard let content = saved.content else { throw ClientError.invalidResponse }
            let confirmation = try JSONDecoder().decode(MediaPublicationConfirmation.self, from: content)
            publicationConfirmation = confirmation
            if case .pending = result {
                if confirmation.item.opaqueID == entry.id.id.opaqueID,
                   let current = try? await MediaReview.read(client, entry: entry, checkListedTarget: false),
                   current.state == "draft" {
                    try await desk.show(current, in: state)
                }
                return true
            }
            try await resolvePublication(result, confirmation: confirmation, useCurrentTarget: useCurrentTarget)
            return true
        } else if publication?.isPending == true {
            publication = nil
            publicationConfirmation = nil
        }
        return false
    }

    @MainActor private func resolvePublication(
        _ result: OwnerResult, confirmation: MediaPublicationConfirmation, useCurrentTarget: Bool
    ) async throws {
        do {
            if let current = try await confirmation.published(from: result, client: client, entry: entry) { try await desk.show(current, in: state) }
        } catch WatchIssue.changed where useCurrentTarget && state.decision == .none {
            let current = try await MediaReview.read(client, entry: entry, checkListedTarget: false)
            // An explicit refresh can start a decision for a new published basis.
            // It cannot resume an unresolved decision or substitute an unrelated publication.
            guard case .committed(_, let data) = result, current.state == "open",
                  data["manifest"]["id"].string.opaqueID == current.manifest.opaqueID,
                  data["manifest"]["digest"].string == current.manifestDigest,
                  confirmation.item.opaqueID == entry.id.id.opaqueID,
                  current.target["published_from_target_id"].string.opaqueID == confirmation.selected.id.opaqueID
            else { throw WatchIssue.changed }
            try await desk.show(current, in: state)
            watched = .init()
            issue = "The published basis changed. Inspect the current originals before signing."
        }
    }

    @MainActor private func prepare(_ review: MediaReview) async {
        await run {
            let target = MediaFeature.publication.scope(for: entry)
            guard inspection(review) != nil, try await client.featureCommand(for: target) == nil else { throw WatchIssue.changed }
            let plan = try await MediaPublication.read(client, project: entry.requiredProject(), round: review.roundID)
            try plan.verifySelection(review: review, inspected: inspection(review))
            guard try await client.featureCommand(for: target) == nil else { throw WatchIssue.changed }
            preview = plan
        }
    }

    @MainActor private func changeContext(_ kind: MediaContextConfirmation.Action, review: MediaReview, retry: String? = nil) async {
        await run {
            let scope = MediaFeature.context.scope(for: entry)
            let reason = kind == .reconcile ? reconciliationReason : nil
            let result: OwnerResult
            if let retry {
                guard contextApproval?.id.opaqueID == retry.opaqueID else { throw WatchIssue.changed }
                let saved = try contextConfirmation ?? .init(kind, review: review, reason: reason)
                result = try await saved.retry(retry, review: review, using: client)
            } else {
                let confirmed = try MediaContextConfirmation(kind, review: review, reason: reason)
                result = try await confirmed.send(review: review, using: client)
                contextConfirmation = confirmed
            }
            contextApproval = result
            syncRetryContext()
            if case .committed = result {
                try await client.retireFeature(scope, commandID: result.id)
                contextConfirmation = nil
                didSend()
                let current = try await MediaReview.read(client, entry: entry, checkListedTarget: false)
                watched = .init()
                try await desk.show(current, in: state)
            }
        }
    }

    @MainActor private func publish(_ preview: MediaPublication? = nil, review: MediaReview, retry: String? = nil) async {
        await run {
            let target = MediaFeature.publication.scope(for: entry)
            let confirmed: MediaPublicationConfirmation
            let plan: MediaPublication
            if let retry {
                guard publication?.id.opaqueID == retry.opaqueID, let saved = publicationConfirmation,
                      saved.item.opaqueID == entry.id.id.opaqueID
                else { throw WatchIssue.changed }
                let current = try await MediaPublication.read(client, project: entry.requiredProject(), round: review.roundID)
                plan = try saved.retryPlan(from: current)
                confirmed = saved
            } else {
                guard let preview, publication == nil, try await client.featureCommand(for: target) == nil else {
                    throw WatchIssue.changed
                }
                plan = try await preview.staged(using: client, project: entry.requiredProject())
                confirmed = try .init(item: entry.id.id, plan: plan)
            }
            let action = try plan.action(review: review, client: client, inspected: inspection(review))
            let scope = try await client.currentScope()
            let result: OwnerResult
            if let retry {
                result = try await action.retry(retry, using: client, scope: scope, feature: target)
            } else {
                result = try await action.send(using: client, scope: scope,
                                               feature: .init(scope: target, content: JSONEncoder().encode(confirmed)))
            }
            publication = result
            publicationConfirmation = confirmed
            self.preview = nil
            if case .committed = result { didSend() }
            if let current = try await confirmed.published(from: result, client: client, entry: entry) { try await desk.show(current, in: state) }
        }
    }
}

struct MediaReviewSummary: View {
    let review: MediaReview
    let title: String

    var body: some View {
        Text(review.target.text("title") ?? title).checklistFont(.title).accessibilityAddTraits(.isHeader)
        facts(review.round, fields: ["title", "state", "revision", "context_id", "observed_context_token"])
        facts(review.target, fields: ["id", "revision", "review_basis_signature", "published_from_target_id"])
        if review.item["decision"] != .null {
            Text("Previous decision").checklistFont(.sectionTitle)
            facts(review.item["decision"], fields: ["disposition", "note", "created_at", "target_id"])
        }
        if review.evidence.isEmpty { Text("Evidence for this target is unavailable.").foregroundStyle(.secondary) }
        if review.hasUnversionedOriginal { Text(ownerIssue(MediaInspectionIssue.heldVersionMissing)).foregroundStyle(.secondary) }
    }
}

struct MediaReadyItems: View {
    let items: [MediaSelection]
    let decided: String

    var body: some View {
        LazyVStack(alignment: .leading) {
            ForEach(items, id: \.id.opaqueID) { item in
                VStack(alignment: .leading) {
                    Text(item.id.opaqueID == decided.opaqueID ? "\(item.title) · decision item" : item.title)
                    Text("Revision \(item.revision) · \(item.target) · \(item.basis)")
                        .font(.caption.monospaced()).textSelection(.enabled)
                }
            }
        }
    }
}

/// What became of the actions of a review, in the order in which the owner takes them.
struct MediaReceipts: View {
    let notice: String?, context: OwnerResult?, publication: OwnerResult?, decision: OwnerResult?
    let busy: Bool
    let acknowledge: (() -> Void)?, refresh: () -> Void

    var body: some View {
        if let notice { Text(notice).foregroundStyle(.secondary) }
        if let context { OwnerReceiptView(result: context, title: "Context action", recover: refresh) }
        if let publication {
            OwnerReceiptView(result: publication, title: "Publication", recover: refresh)
            if case .committed = publication, decision == nil { Text("Decision pending") }
        }
        if let decision { OwnerReceiptView(result: decision, title: "Decision", waiting: MediaDecisionIssue.waiting, recover: refresh) }
        if let decision, case .committed(_, let data) = decision {
            facts(data, fields: ["target_id", "disposition"])
            if let acknowledge { Button("Acknowledge receipt", action: acknowledge).disabled(busy) }
        }
    }
}
