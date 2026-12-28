import ChecklistTransport
import Foundation

enum CaptureSelection: Sendable {
    case file(URL)
    case image(Data)

    func stage(in staging: CaptureStaging) async throws -> StagedTicketAttachment {
        try Task.checkCancellation()
        switch self {
        case .file(let url): return try staging.copy(url)
        case .image(let bytes): return try staging.copy(CapturePasteboardImage.png(bytes), name: "Screenshot.png")
        }
    }
}

extension CaptureEditor {
    func addFiles(_ selections: [CaptureSelection], inputID: UUID? = nil, activeInputs: Set<UUID> = []) async {
        guard canEdit, !selections.isEmpty else { return }
        if let inputID, draft.processedInputs?.contains(inputID) == true { return }
        let before = draft.files ?? []
        guard draft.attachmentCount + selections.count <= 20 else {
            report(CaptureInputError.tooManyFiles)
            return
        }
        busy = true
        defer { busy = false }
        issue = nil
        var staged: [StagedTicketAttachment] = []
        for selection in selections {
            do { staged.append(try await selection.stage(in: staging)) }
            catch {
                report(error)
                if Task.isCancelled { break }
            }
        }
        await storeSelection(before: before, staged: staged, inputID: inputID, activeInputs: activeInputs)
    }

    private func storeSelection(before: [StagedTicketAttachment], staged: [StagedTicketAttachment],
                                inputID: UUID?, activeInputs: Set<UUID>) async {
        guard !staged.isEmpty else { return }
        let receipts = draft.processedInputs
        draft.files = before + staged
        if let inputID { draft.processedInputs = (receipts ?? []).intersection(activeInputs).union([inputID]) }
        do { try await save() }
        catch {
            draft.files = before
            draft.processedInputs = receipts
            staged.forEach { staging.discard($0.id) }
            report(error)
        }
    }

    func removeFile(_ file: StagedTicketAttachment) async {
        guard canEdit else { return }
        await removeFiles([file])
    }

    func removeQueuedFiles() async {
        guard canEdit else { return }
        await removeFiles(draft.files ?? [], includingReferences: true)
    }

    private func removeFiles(_ files: [StagedTicketAttachment], includingReferences: Bool = false) async {
        let before = draft
        if includingReferences { draft.references = nil }
        busy = true
        defer { busy = false }
        let discarded = Set(files.map(\.id))
        draft.files?.removeAll { discarded.contains($0.id) }
        do {
            try await save()
            files.forEach { staging.discard($0.id) }
        } catch {
            draft = before
            report(error)
        }
    }
}
