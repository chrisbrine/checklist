import ChecklistStyle
import ChecklistTransport
import SwiftUI

struct OwnerMediaView: View {
    @Environment(\.ownerInboxReadNamespace) private var readNamespace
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
            if let review { detail(review) }
            else if issue == nil, decision == nil { ProgressView("Opening review…") }
            if let contextNotice { Text(contextNotice).foregroundStyle(.secondary) }
            if let contextApproval {
                OwnerReceiptView(result: contextApproval, title: "Context action") { Task { await refresh() } }
            }
            if let publication {
                OwnerReceiptView(result: publication, title: "Publication") { Task { await refresh() } }
                if case .committed = publication, decision == nil { Text("Decision pending") }
            }
            decisionReceipt
            Button("Refresh review") { Task { await refresh(useCurrentTarget: true) } }.disabled(busy)
        }
        .task { await refresh() }
    }

    @ViewBuilder private var decisionReceipt: some View {
        if let decision {
            OwnerReceiptView(result: decision, title: "Decision") { Task { await refresh() } }
            if case .committed(_, let data) = decision {
                facts(data, fields: ["target_id", "disposition"])
                if !decisionConsumed { acknowledgeButton(decision) }
            }
        }
    }

    private func acknowledgeButton(_ decision: OwnerResult) -> some View {
        Button("Acknowledge receipt") {
            Task { await acknowledge(decision) }
        }
        .disabled(busy)
    }

    @MainActor private func acknowledge(_ decision: OwnerResult) async {
        await run {
            try await MediaDecisionConfirmation.consume(decision, for: entry, using: client)
            decisionConsumed = true
            didSend()
        }
    }

    private func detail(_ review: MediaReview) -> some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            Text(review.target.text("title") ?? entry.title).checklistFont(.title).accessibilityAddTraits(.isHeader)
            facts(review.round, fields: ["title", "state", "revision", "context_id", "observed_context_token"])
            facts(review.target, fields: ["id", "revision", "review_basis_signature", "published_from_target_id"])
            if review.item["decision"] != .null {
                Text("Previous decision").checklistFont(.sectionTitle)
                facts(review.item["decision"], fields: ["disposition", "note", "created_at", "target_id"])
            }
            if review.evidence.isEmpty {
                Text("Evidence for this target is unavailable.").foregroundStyle(.secondary)
            }
            if review.hasUnversionedOriginal {
                Text(ownerIssue(MediaInspectionIssue.heldVersionMissing)).foregroundStyle(.secondary)
            }
            OwnerInspectionView(targets: review.evidence.filter(\.canInspect), client: client, inspected: $inspected)
                .id(review.evidence)
            if review.state == "draft" {
                draftActions(review)
            } else if case .pending(let id) = decision, let confirmation = decisionConfirmation {
                Text(confirmation.disposition == "accepted" ? "Approve" : label(confirmation.disposition))
                if !confirmation.note.isEmpty { Text(confirmation.note) }
                if let winner = confirmation.winner { Text(winner) }
                Button("Retry original decision") { Task { await decide(review, retry: id) } }
                    .disabled(inspection(review) == nil)
            } else if decision == nil {
                decisionForm(review)
            }
        }
        .disabled(busy)
    }

    @ViewBuilder private func draftActions(_ review: MediaReview) -> some View {
        if case .pending(let id) = contextApproval, review.needsProjectContext || review.hasContextAttention {
            retryContext(review, id: id)
        } else if review.needsProjectContext {
            contextFacts(.approve, review: review)
            Button("Approve this context") {
                Task { await changeContext(.approve, review: review) }
            }
        } else if review.hasContextAttention {
            contextFacts(.reconcile, review: review)
            TextField("Reason for applying these changes", text: $reconciliationReason).textFieldStyle(.roundedBorder)
            Button("Apply these context changes") {
                Task { await changeContext(.reconcile, review: review) }
            }
            .disabled(reconciliationReason.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        } else if publication == nil {
            publicationPreview(review)
        } else if case .pending(let id) = publication, let confirmation = publicationConfirmation,
                  confirmation.item.opaqueID == entry.id.id.opaqueID {
            Button("Retry original publication") { Task { await publish(review: review, retry: id) } }
                .disabled(inspection(review) == nil)
        }
    }

    @ViewBuilder private func retryContext(_ review: MediaReview, id: String) -> some View {
        if let saved = contextConfirmation {
            if (try? saved.action(review: review, client: client)) != nil {
                contextFacts(saved.kind, review: review)
                if let reason = saved.reason { Text(reason) }
                Button("Retry original context action") {
                    Task { await changeContext(saved.kind, review: review, retry: id) }
                }
            } else {
                Text("The context changed after this action was confirmed.").foregroundStyle(.secondary)
            }
        } else {
            let kind: MediaContextConfirmation.Action = review.needsProjectContext ? .approve : .reconcile
            contextFacts(kind, review: review)
            if kind == .reconcile {
                TextField("Original reason", text: $reconciliationReason).textFieldStyle(.roundedBorder)
            }
            Button("Retry original context action") { Task { await changeContext(kind, review: review, retry: id) } }
                .disabled(kind == .reconcile && reconciliationReason.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        }
    }

    @ViewBuilder private func publicationPreview(_ review: MediaReview) -> some View {
        Button("Preview ready items") { Task { await prepare(review) } }
            .disabled(inspection(review) == nil)
        if let preview {
            Text("Ready items in \(review.round.text("title") ?? review.roundID)").font(.headline)
            readyItems(preview.items)
            Button("Publish these ready items") { Task { await publish(preview, review: review) } }
                .disabled(inspection(review) == nil)
        }
    }

    private func readyItems(_ items: [MediaSelection]) -> some View {
        LazyVStack(alignment: .leading) {
            ForEach(items, id: \.id.opaqueID) { item in
                VStack(alignment: .leading) {
                    Text(item.id.opaqueID == entry.id.id.opaqueID ? "\(item.title) · decision item" : item.title)
                    Text("Revision \(item.revision) · \(item.target) · \(item.basis)")
                        .font(.caption.monospaced()).textSelection(.enabled)
                }
            }
        }
    }

    @ViewBuilder private func contextFacts(_ kind: MediaContextConfirmation.Action, review: MediaReview) -> some View {
        switch kind {
        case .approve:
            Text("Project context approval required").font(.headline)
            facts(review.round["project_context_approval"], fields: ["id", "project_revision", "sha256", "summary", "body"])
        case .reconcile:
            Text("Review context changes").font(.headline)
            ForEach(Array(review.round["attention"].array.enumerated()), id: \.offset) { _, change in
                facts(change, fields: ["id", "reason", "source_id", "proposed_type_revision_id"])
            }
            ForEach(Array(review.round["attention_sources"].array.enumerated()), id: \.offset) { _, source in
                facts(source, fields: ["id", "revision", "kind", "title", "summary", "body"])
            }
        }
    }

    @ViewBuilder private func decisionForm(_ review: MediaReview) -> some View {
        let choices = review.item["owner_dispositions"].array.compactMap(\.string)
        if !choices.isEmpty {
            Picker("Disposition", selection: $disposition) {
                Text("Choose…").tag("")
                ForEach(choices, id: \.self) { choice in
                    Text(choice == "accepted" ? "Approve" : label(choice)).tag(choice)
                }
            }
            if disposition == "accepted", review.candidates.count > 1 {
                Picker("Approved candidate", selection: Binding(get: { winner.opaqueID }, set: { winner = $0.rawValue })) {
                    Text("Choose…").tag("".opaqueID)
                    ForEach(review.candidates, id: \.opaqueID) { Text($0).tag($0.opaqueID) }
                }
            }
            TextField("Decision note", text: $note, axis: .vertical).textFieldStyle(.roundedBorder)
            Button("Sign decision for \(review.target.text("title") ?? review.targetID)") {
                Task { await decide(review) }
            }
            .buttonStyle(.borderedProminent).tint(.checklistAccent)
            .disabled(inspection(review) == nil || disposition.isEmpty)
        }
    }

    private func inspection(_ review: MediaReview) -> MediaInspection? {
        guard let target = review.inspection, Set(target.evidence).isSubset(of: inspected) else { return nil }
        return target
    }

    @MainActor private func run(_ perform: () async throws -> Void) async {
        guard !busy else { return }
        busy = true
        issue = nil
        defer { busy = false }
        do {
            try await OwnerReadNamespace.$current.withValue(readNamespace) { try await perform() }
        }
        catch is CancellationError { return }
        catch { issue = ownerIssue(error) }
    }

    @MainActor private func refresh(useCurrentTarget: Bool = false) async {
        await run {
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

    @MainActor private func decide(_ review: MediaReview, retry: String? = nil) async {
        await run {
            let target = MediaFeature.decision.scope(for: entry)
            let confirmed: MediaDecisionConfirmation
            if let retry {
                guard decision?.id.opaqueID == retry.opaqueID, let saved = decisionConfirmation else { throw WatchIssue.changed }
                confirmed = saved
            } else {
                guard decision == nil, try await client.featureCommand(for: target) == nil else { throw WatchIssue.changed }
                confirmed = .init(disposition: disposition, note: note, winner: winner.isEmpty ? nil : winner)
            }
            let result: OwnerResult
            if let retry {
                let action = try confirmed.action(review: review, inspected: inspection(review), client: client)
                let scope = try await client.currentScope()
                result = try await action.retry(retry, using: client, scope: scope, feature: target)
            } else {
                result = try await confirmed.send(review: review, inspected: inspection(review), using: client)
            }
            decision = result
            decisionConfirmation = confirmed
            if case .committed = result { didSend() }
        }
    }
}
