import ChecklistOwner
import ChecklistTransport
import Foundation

extension CaptureEditor {
    func submit() async -> WatchID? {
        guard canSubmit else { return nil }
        busy = true
        defer { busy = false }
        issue = nil
        do {
            let ticket = try await ensureTicket()
            guard let ticket, try await publishReferences(ticket), try await publishFiles(ticket) else { return nil }
            try await saveDismissableDraft()
            return ticket
        } catch {
            if draft.created == nil, (try? await client.featureCommand(for: draft.target) == nil) == true {
                draft.pending = false
                try? await save()
            }
            report(error)
            return nil
        }
    }

    private func ensureTicket() async throws -> WatchID? {
        if let created = draft.created {
            let ticket = WatchID(draft.project, created.id)
            try await save()
            try await retireCreate(created.command)
            return ticket
        }
        draft.pending = true
        try await save()
        switch try await draft.submit(using: client) {
        case .pending:
            issue = "Ticket creation is pending. Check again to continue the same request."
            return nil
        case let .committed(command, row):
            let ticket = try draft.createdTicket(row)
            let revision = draft.references?.isEmpty == false ? try row.requiredRevision() : nil
            draft.created = .init(id: ticket.id, command: command, revision: revision)
            try await save()
            try await retireCreate(command)
            return ticket
        }
    }

    private func retireCreate(_ command: String) async throws {
        if try await client.featureCommand(for: draft.target) != nil {
            try await client.retireFeature(draft.target, commandID: command)
        }
    }

    private func publishFiles(_ ticket: WatchID) async throws -> Bool {
        try await finishFile(ticket)
        while let file = draft.files?.first {
            try Task.checkCancellation()
            switch try await file.send(to: ticket, using: client) {
            case .pending:
                issue = "Attachment publication is pending. Check again to continue the same request."
                return false
            case let .committed(command, _):
                draft.files?.removeFirst()
                draft.settledFile = .init(file: file, command: command)
                try await save()
                try await finishFile(ticket)
            }
        }
        return true
    }

    private func finishFile(_ ticket: WatchID) async throws {
        guard let finished = draft.settledFile else { return }
        try await save()
        try await finished.file.acknowledge(finished.command, ticket: ticket, using: client)
        draft.settledFile = nil
        try await save()
    }

    private func saveDismissableDraft() async throws {
        let old = draft
        draft = draft.followingDraft()
        do { try await save() }
        catch {
            draft = old
            throw error
        }
    }
}
