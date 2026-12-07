import Foundation
import Observation

@MainActor @Observable
final class TicketDraftJournal {
    private var saving: Task<Void, Never>?
    private(set) var submitting = false
    private(set) var issue: String?

    func stage<D: Encodable & Sendable>(_ value: D, form: TicketActionForm, context: TicketFormContext) {
        guard !context.session.blocked, !submitting else { return }
        let channel = context.channel
        saving?.cancel()
        saving = Task {
            if !Task.isCancelled { await save(value, form: form, channel: channel) }
        }
    }

    func submit<D: Encodable & Sendable>(
        _ value: D, form: TicketActionForm, context: TicketFormContext, command: () throws -> TicketMutation
    ) {
        guard context.canWrite, !submitting else { return }
        let validated: TicketMutation
        do { validated = try command() }
        catch { context.session.display(error); return }

        submitting = true
        saving?.cancel()
        Task {
            defer { submitting = false }
            if await save(value, form: form, channel: context.channel) { context.run(validated) }
        }
    }

    @discardableResult private func save<D: Encodable & Sendable>(
        _ value: D, form: TicketActionForm, channel: TicketActionChannel
    ) async -> Bool {
        do {
            try await channel.saveDraft(value, form: form)
            if !Task.isCancelled { issue = nil }
            return true
        } catch {
            if !Task.isCancelled {
                issue = "Draft not saved on this Mac. Your edits are still in this form."
            }
            return false
        }
    }
}
