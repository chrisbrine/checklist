import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct OwnerMediaView: View {
    /// The client sends one decision at a time. On the page the next card waits for its turn.
    private static let turns = TakeTurns(1)
    private static let unsent = "The round changed at that moment, so nothing was sent. Press again."
    @Environment(\.ownerInboxReadNamespace) private var readNamespace
    @Environment(\.mediaDecisionDrafts) private var drafts
    @Environment(\.takePage) private var page
    let entry: InboxEntry
    let client: ChecklistClient
    let didSend: () -> Void
    var preferredDisposition = ""
    @State private var review: MediaReview?
    @State private var inspected = Set<MediaOriginal>()
    @State private var preview: MediaPublication?
    @State private var publicationConfirmation: MediaPublicationConfirmation?
    @State private var decisionConfirmation: MediaDecisionConfirmation?
    @State private var publication: OwnerResult?
    @State private var decision: OwnerResult?
    @State private var decisionConsumed = false
    @State private var contextApproval: OwnerResult?
    @State private var contextConfirmation: MediaContextConfirmation?
    @State private var contextNotice: String?
    @State private var note = ""
    @State private var reconciliationReason = ""
    @State private var winner = ""
    @State private var disposition = ""
    @State private var busy = false
    @State private var issue: String?
    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            if let issue { OwnerIssueBanner(issue) }
            if let page, let review { card(review, on: page) }
            else if let review { detail(review) }
            else if issue == nil, decision == nil { ProgressView("Opening review…") }
            MediaReceipts(notice: contextNotice, context: contextApproval, publication: publication, decision: decision, busy: busy,
                          acknowledge: decisionConsumed ? nil : { result in Task { await acknowledge(result) } },
                          refresh: { Task { await refresh() } })
            if page == nil || review == nil {
                Button("Refresh review") { Task { await refresh(useCurrentTarget: true) } }.disabled(busy)
                OwnerStepHint(text: working)
            }
        }
        .task { await refresh() }
        .task(id: page?.version) { await follow() }
        .overlay(alignment: .bottom) {
            drafts?.editor(.init(client: client, item: .init(entry.id.project ?? "", entry.id.id), fence: review?.fence,
                                 note: $note, winner: $winner, committed: decision?.isPending == false))
        }
    }

    private func card(_ review: MediaReview, on page: TakePage) -> some View {
        MediaDecisionCard(review: review, client: client, page: page, inspected: $inspected, note: $note, winner: $winner, busy: busy,
                          canDecide: review.state == "open" && decision == nil,
                          decide: { choice in Task { await decide(review, choice) } },
                          clear: { flag in Task { await clear(flag, review) } }) { detail(review) }
    }

    private var working: String? { busy && review != nil ? "Working. The buttons return when this step ends." : nil }

    @MainActor private func acknowledge(_ decision: OwnerResult) async {
        await run {
            try await MediaDecisionConfirmation.consume(decision, for: entry, using: client)
            decisionConsumed = true
            didSend()
        }
    }

    private func detail(_ review: MediaReview) -> some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            if page == nil {
                MediaReviewSummary(review: review, title: entry.title)
                OwnerInspectionView(targets: review.evidence.filter(\.canInspect), client: client, inspected: $inspected,
                                    openingInspects: true)
                    .id(review.evidence)
            }
            if review.state == "draft" {
                draftActions(review)
            } else if case .pending(let id) = decision, let confirmation = decisionConfirmation {
                Text(MediaDecisionStep.title(confirmation.disposition))
                if !confirmation.note.isEmpty { Text(confirmation.note) }
                if let winner = confirmation.winner { Text(winner) }
                OwnerStepButton("Retry original decision",
                                blocked: MediaDecisionStep.decision(review, inspected: inspected, choice: confirmation)) {
                    Task { await decide(review, confirmation, retry: id) }
                }
            } else if decision == nil, page == nil {
                MediaDecisionForm(review: review, inspected: inspected, disposition: $disposition, note: $note,
                                  winner: $winner) { choice in Task { await decide(review, choice) } }
            }
        }
        .disabled(busy)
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
            OwnerStepButton("Retry original publication", blocked: MediaDecisionStep.inspection(review, inspected: inspected)) {
                Task { await publish(review: review, retry: id) }
            }
        }
    }

    @ViewBuilder private func retryContext(_ review: MediaReview, id: String) -> some View {
        if let saved = contextConfirmation {
            if (try? saved.action(review: review, client: client)) != nil {
                mediaContextFacts(saved.kind, review: review)
                if let reason = saved.reason { Text(reason) }
                Button("Retry original context action") {
                    Task { await changeContext(saved.kind, review: review, retry: id) }
                }
            } else {
                Text("The context changed after this action was confirmed.").foregroundStyle(.secondary)
            }
        } else {
            let kind: MediaContextConfirmation.Action = review.needsProjectContext ? .approve : .reconcile
            mediaContextFacts(kind, review: review)
            if kind == .reconcile {
                TextField("Original reason", text: $reconciliationReason).textFieldStyle(.roundedBorder)
            }
            OwnerStepButton("Retry original context action",
                            blocked: kind == .reconcile ? MediaDecisionStep.reason(reconciliationReason) : nil) {
                Task { await changeContext(kind, review: review, retry: id) }
            }
        }
    }

    @ViewBuilder private func publicationPreview(_ review: MediaReview) -> some View {
        let blocked = MediaDecisionStep.inspection(review, inspected: inspected)
        OwnerStepButton("Preview ready items", blocked: blocked) { Task { await prepare(review) } }
        if let preview {
            Text("Ready items in \(review.round.text("title") ?? review.roundID)").font(.headline)
            MediaReadyItems(items: preview.items, decided: entry.id.id)
            OwnerStepButton("Publish these ready items", blocked: blocked) { Task { await publish(preview, review: review) } }
        }
    }

    private func inspection(_ review: MediaReview) -> MediaInspection? {
        guard let target = review.inspection, Set(target.evidence).isSubset(of: inspected) else { return nil }
        return target
    }

    @MainActor private func run(repeatsEndedReads: Bool = false, ended: String? = nil, _ perform: () async throws -> Void) async {
        guard !busy else { return }
        busy = true
        issue = nil
        defer { busy = false }
        for namespace in sequence(first: readNamespace, next: { _ in .some(UUID().uuidString) }) {
            do { return try await OwnerReadNamespace.$current.withValue(namespace) { try await perform() } }
            catch is CancellationError where repeatsEndedReads && !Task.isCancelled { continue }
            catch { issue = error is CancellationError ? ended : ownerIssue(error); return }
        }
    }

    @MainActor private func refresh(useCurrentTarget: Bool = false) async {
        await run(repeatsEndedReads: true) {
            if let (result, confirmation) = try await MediaDecisionConfirmation.recover(for: entry, using: client) {
                decision = result
                decisionConfirmation = confirmation
                if case .committed = result { return }
            } else if decision?.isPending == true {
                decision = nil
                decisionConfirmation = nil
            }
            let currentContextReview = try await recoverContext()
            if let currentContextReview, currentContextReview.needsProjectContext || currentContextReview.hasContextAttention {
                setReview(currentContextReview)
                return
            }
            if try await recoverPublication(useCurrentTarget: useCurrentTarget) { return }
            let current = if let currentContextReview {
                currentContextReview
            } else {
                try await MediaReview.read(client, entry: entry, checkListedTarget: !useCurrentTarget && contextApproval == nil)
            }
            setReview(current)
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
                try await client.retireFeature(contextScope, commandID: saved.id)
                contextConfirmation = nil
            }
        } else if contextApproval?.isPending == true {
            contextApproval = nil
            contextConfirmation = nil
        }
        return nil
    }

    @MainActor private func recoverMissingContext(
        _ receipt: CommandReceipt?, commandID: String, review current: MediaReview
    ) async throws {
        if receipt == nil, let confirmation = contextConfirmation {
            contextApproval = try await confirmation.recoverMissingReceipt(commandID, review: current, using: client)
            if contextApproval == nil {
                contextConfirmation = nil
                reconciliationReason = ""
                contextNotice = "The earlier context action did not reach the server."
            }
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
                    setReview(current)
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
            if let current = try await confirmation.published(from: result, client: client, entry: entry) {
                setReview(current)
            }
        } catch WatchIssue.changed where useCurrentTarget && decision == nil {
            let current = try await MediaReview.read(client, entry: entry, checkListedTarget: false)
            // An explicit refresh can start a decision for a new published basis.
            // It cannot resume an unresolved decision or substitute an unrelated publication.
            guard case .committed(_, let data) = result, current.state == "open",
                  data["manifest"]["id"].string.opaqueID == current.manifest.opaqueID,
                  data["manifest"]["digest"].string == current.manifestDigest,
                  confirmation.item.opaqueID == entry.id.id.opaqueID,
                  current.target["published_from_target_id"].string.opaqueID == confirmation.selected.id.opaqueID
            else { throw WatchIssue.changed }
            setReview(current)
            inspected = []
            issue = "The published basis changed. Inspect the current originals before signing."
        }
    }

    private func setReview(_ current: MediaReview) {
        if review?.inspection != current.inspection || review?.fence != current.fence {
            inspected = []
            preview = nil
            disposition = review == nil ? preferredDisposition : ""
            winner = ""
        }
        review = current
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
            if case .committed = result {
                try await client.retireFeature(scope, commandID: result.id)
                contextConfirmation = nil
                didSend()
                let current = try await MediaReview.read(client, entry: entry, checkListedTarget: false)
                inspected = []
                setReview(current)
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
            if let current = try await confirmed.published(from: result, client: client, entry: entry) { setReview(current) }
        }
    }

    /// Reads the review again after a change on the page. The owner goes on typing, and a running step is not touched.
    @MainActor private func follow() async {
        guard review != nil, !busy else { return }
        if let current = try? await MediaReview.read(client, entry: entry), !busy, !Task.isCancelled { setReview(current) }
    }

    @MainActor private func clear(_ flag: MediaSuggestion, _ review: MediaReview) async {
        await run(ended: Self.unsent) {
            try await flag.clear(from: review, using: client)
            if flag.keeps(flag.disposition, note: note) { note = "" }
            // The flag is cleared now. A read that ends here must not say that nothing was sent.
            if let current = try? await MediaReview.read(client, entry: entry) { setReview(current) }
            didSend()
        }
    }

    /// On the page the card shows the saved decision itself, so its receipt needs no other step.
    @MainActor private func settle(_ result: OwnerResult) async throws {
        try await MediaDecisionConfirmation.consume(result, for: entry, using: client)
        (decision, decisionConfirmation, note, winner) = (nil, nil, "", "")
        if let current = try? await MediaReview.read(client, entry: entry) { setReview(current) }
    }

    @MainActor private func decide(_ review: MediaReview, _ confirmed: MediaDecisionConfirmation, retry: String? = nil) async {
        await run(ended: Self.unsent) {
            let target = MediaFeature.decision.scope(for: entry)
            let result: OwnerResult
            if let retry {
                guard decision?.id.opaqueID == retry.opaqueID, decisionConfirmation == confirmed else { throw WatchIssue.changed }
                let action = try confirmed.action(review: review, inspected: inspection(review), client: client)
                let scope = try await client.currentScope()
                result = try await action.retry(retry, using: client, scope: scope, feature: target)
            } else {
                guard decision == nil, try await client.featureCommand(for: target) == nil else { throw WatchIssue.changed }
                result = try await Self.turns.take { try await confirmed.send(review: review, inspected: inspection(review), using: client) }
            }
            decision = result
            decisionConfirmation = confirmed
            guard case .committed = result else { return }
            didSend()
            if page != nil { try await settle(result) }
        }
    }
}
