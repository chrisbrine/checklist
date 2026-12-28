import ChecklistFileReferences
import ChecklistOwner
import ChecklistTransport
import Foundation
import Observation

@MainActor @Observable
final class CaptureEditor {
    let client: ChecklistClient
    let draftID: String?
    let staging: CaptureStaging
    let references: FileReferenceService
    var draft = TicketCapture()
    var issue: String?
    var busy = false
    private(set) var loaded = false
    private(set) var epics: [CaptureEpic] = []
    private(set) var cursor: String?
    private(set) var reading = false
    private(set) var defaults = CaptureDefaults(.null)
    private var epicRead = UUID()
    @ObservationIgnored private var saveTask: Task<Void, any Error>?

    init(client: ChecklistClient, draftID: String?, staging: CaptureStaging = .application,
         signer: any FileProofSigning = MacHostFileProofSigner(), now: @escaping @Sendable () -> Date = Date.init) {
        references = FileReferenceService(client: client, signer: signer, now: now)
        self.client = client
        self.draftID = draftID
        self.staging = staging
    }

    var kind: CaptureKind {
        get { draft.kind ?? defaults.initialKind }
        set {
            guard newValue != kind else { return }
            draft.kind = newValue
            if let fields = draft.starterFields {
                let keys = Set(newValue.fields.map(\.key))
                draft.starterFields = fields.filter { keys.contains($0.key) }
            }
        }
    }

    var canEdit: Bool { loaded && !busy && !draft.pending && draft.created == nil }
    var canChangeProject: Bool {
        canEdit && draft.epicDraft?.pending != true && (draft.project.isEmpty || draft.attachmentCount == 0)
    }
    var canSubmit: Bool {
        loaded && !busy && draft.epicDraft?.pending != true &&
            (draft.created != nil || draft.pending || (draft.ready && defaults.kinds.contains(kind)))
    }

    func restore(initialProject: String?, initialEpic: String? = nil) async {
        guard !loaded, !busy, !Task.isCancelled else { return }
        busy = true
        defer { busy = false }
        do {
            draft = try await TicketCapture.restore(using: client, draftID: draftID) ??
                TicketCapture(project: initialProject ?? "", epic: initialEpic ?? "")
            try Task.checkCancellation()
            try? await finishEpic()
            loaded = true
        } catch {
            report(error)
        }
    }

    func readProject(_ project: CaptureProject?) async {
        epicRead = UUID()
        reading = false
        defaults = project?.defaults ?? CaptureDefaults(.null)
        epics = []
        cursor = nil
        guard let project, !project.archived else { return }
        async let observed = try? CaptureDirectory.defaults(for: project, using: client)
        await readEpics(project: project.id, cursor: nil)
        let current = await observed
        guard !Task.isCancelled, project.id.opaqueID == draft.project.opaqueID else { return }
        if let current { defaults = current }
        if !draft.pending && draft.created == nil && draft.kind == nil {
            draft.kind = defaults.initialKind
        }
    }

    func readEpics(project: String, cursor requested: String?) async {
        let request = UUID()
        epicRead = request
        reading = true
        defer { if epicRead == request { reading = false } }
        do {
            let page = try await CaptureDirectory.epics(using: client, project: project, cursor: requested)
            guard !Task.isCancelled, epicRead == request, draft.project.opaqueID == project.opaqueID else { return }
            let existing = requested == nil || page.reset ? [] : epics
            var seen = Set(existing.map { $0.id.opaqueID })
            epics = existing + page.epics.filter { seen.insert($0.id.opaqueID).inserted }
            cursor = page.cursor
        } catch {
            if !Task.isCancelled, epicRead == request, draft.project.opaqueID == project.opaqueID { report(error) }
        }
    }

    func createEpic() async {
        guard canEdit, var epicDraft = draft.epicDraft else { return }
        guard epicDraft.pending || !draft.title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        busy = true
        defer { busy = false }
        issue = nil
        let project = draft.project
        epicDraft.pending = true
        draft.epicDraft = epicDraft
        do {
            try await finishEpic()
            try await save()
            let result = try await epicDraft.submit(using: client, project: project)
            try await acceptEpic(result, draft: epicDraft, project: project)
        } catch {
            if (try? await client.featureCommand(for: epicDraft.target(project: project)) == nil) == true {
                draft.epicDraft?.pending = false
                try? await save()
            }
            report(error)
        }
    }

    private func acceptEpic(_ result: OwnerResult, draft started: CaptureEpicDraft, project: String) async throws {
        guard case let .committed(command, row) = result else {
            issue = "Epic creation is pending. Check again to continue the same request."
            return
        }
        guard row["project_id"].string.opaqueID == project.opaqueID, let epic = CaptureEpic(row, project: project)
        else { throw ClientError.invalidResponse }
        let before = draft
        draft.epic = epic.id
        draft.epicDraft = nil
        draft.settledEpic = .init(target: started.target(project: project), command: command)
        do { try await save() }
        catch {
            draft = before
            throw error
        }
        epics.removeAll { $0.id.opaqueID == epic.id.opaqueID }
        epics.append(epic)
        try await finishEpic()
    }

    private func finishEpic() async throws {
        guard let settled = draft.settledEpic else { return }
        if try await client.featureCommand(for: settled.target) != nil {
            try await client.retireFeature(settled.target, commandID: settled.command)
        }
        draft.settledEpic = nil
        try await save()
    }

    func save() async throws {
        let predecessor = saveTask
        let value = draft
        let task = Task { [client, draftID] in
            _ = await predecessor?.result
            try await value.save(using: client, draftID: draftID)
        }
        saveTask = task
        try await task.value
    }

    func saveEdits(_ snapshot: TicketCapture) async {
        guard loaded, !busy, snapshot == draft else { return }
        do { try await save() }
        catch { report(error) }
    }

    func flush() async -> Bool {
        guard !busy else { return false }
        if !loaded { return true }
        do {
            try await save()
            return true
        } catch {
            report(error)
            return false
        }
    }

    func flushPresentedInputs(waiting: Bool, draining: Bool) async -> Bool {
        guard !draining, loaded || !waiting else { return false }
        return await flush()
    }

    func report(_ error: Error) {
        if let error = error as? CaptureInputError { issue = error.localizedDescription }
        else if let error = error as? FileReferenceError { issue = error.userMessage }
        else if case ClientError.outcomeUnknown = error {
            issue = "The request is still unconfirmed. Check again to continue the original request."
        }
        else { issue = WatchIssue(error).title }
    }
}
