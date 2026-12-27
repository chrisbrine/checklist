import ChecklistSharedWeb
import ChecklistTicketIntents
import Foundation

/// Records, files, earlier files, and host-extracted links delivered to this view.
/// Every page request is verified against this state; handles are 128-bit random values bound to one generation.
package struct DisplayedTickets {
    package struct RecordKey: Hashable, Sendable {
        package let project: PageID
        package let id: PageID
        package init(_ project: PageID, _ id: PageID) { (self.project, self.id) = (project, id) }
    }

    struct TicketState {
        var key: String
        var revision: String
        var files: [PageID: LinkedFile] = [:]
        var earlierFiles: [PageID: EarlierFileRecord] = [:]
        var links: [VerifiedLink] = []
        var requests = Set<PageID>()
        var findings = Set<PageID>()
        var reviewRequests = Set<PageID>()
    }

    struct GroupState {
        var revision: String
        var links: [VerifiedLink] = []
    }

    struct NoteState {
        var parentTask: PageID?
        var parentTriage: PageID?
        var files: [PageID: LinkedFile] = [:]
        var links: [VerifiedLink] = []
    }

    struct LinkedFile: Equatable {
        let task: PageID
        let attachment: PageID
        let version: String
        let digest: String
        let previewVersion: String?
        let previewDigest: String?
        let linkRevision: String
    }

    struct EarlierFileRecord: Equatable {
        let task: PageID
        let attachment: PageID
        let linkRevision: String
    }

    enum HandleBinding: Equatable {
        case file(project: PageID, file: LinkedFile)
        case earlierFile(project: PageID, file: EarlierFileRecord)
        case link(project: PageID, record: PageID, link: VerifiedLink)
    }

    private(set) var generation = 0
    var tickets: [RecordKey: TicketState] = [:]
    var triages: [RecordKey: GroupState] = [:]
    var epics: [RecordKey: GroupState] = [:]
    var batches = Set<RecordKey>()
    var notes: [RecordKey: NoteState] = [:]
    private var bindings: [TicketHandle: (generation: Int, binding: HandleBinding)] = [:]
    private var fileHandles: [String: TicketHandle] = [:]
    private var earlierHandles: [String: TicketHandle] = [:]
    private var linkHandles: [String: TicketHandle] = [:]

    package init() {}

    package func ticket(project: PageID, id: PageID) -> (key: String, revision: String)? {
        tickets[.init(project, id)].map { ($0.key, $0.revision) }
    }

    package func triageRevision(project: PageID, id: PageID) -> String? { triages[.init(project, id)]?.revision }
    package func epicRevision(project: PageID, id: PageID) -> String? { epics[.init(project, id)]?.revision }
    package func hasBatch(project: PageID, id: PageID) -> Bool { batches.contains(.init(project, id)) }
    package func hasNote(project: PageID, id: PageID) -> Bool { notes[.init(project, id)] != nil }

    package func hasReviewTarget(project: PageID, task: PageID, target: PageID) -> Bool {
        guard let state = tickets[.init(project, task)] else { return false }
        return state.findings.contains(target) || state.reviewRequests.contains(target)
    }

    package func hasRequest(project: PageID, request: PageID) -> Bool {
        tickets.contains { $0.key.project == project && $0.value.requests.contains(request) }
    }

    /// True only for linked attachments, note files, and submission files — never for earlier files.
    package func lists(_ file: PageFile) -> Bool {
        guard let wanted = file.attachment else { return false }
        if let state = tickets[.init(file.project, wanted.ticket)],
           let entry = state.files[wanted.id], matches(entry, file: file, rep: wanted.representation) {
            return true
        }
        return notes.contains { key, note in
            key.project == file.project && note.files[wanted.id].map { matches($0, file: file, rep: wanted.representation) } == true
        }
    }

    private func matches(_ entry: LinkedFile, file: PageFile, rep: String) -> Bool {
        if rep == "preview" {
            return entry.previewVersion == file.version && entry.previewDigest == file.digest
        }
        return entry.version == file.version && entry.digest == file.digest
    }

    package mutating func keep(_ projects: Set<PageID>) {
        generation += 1
        tickets = tickets.filter { projects.contains($0.key.project) }
        triages = triages.filter { projects.contains($0.key.project) }
        epics = epics.filter { projects.contains($0.key.project) }
        batches = batches.filter { projects.contains($0.project) }
        notes = notes.filter { projects.contains($0.key.project) }
        bindings = [:]
        fileHandles = [:]
        earlierHandles = [:]
        linkHandles = [:]
    }

    package func resolveFileManage(project: PageID, task: PageID, handle: TicketHandle) -> FileManageIntent? {
        guard let entry = bindings[handle], entry.generation == generation else { return nil }
        switch entry.binding {
        case let .file(boundProject, file) where boundProject == project && file.task == task:
            return FileManageIntent(
                target: DisplayedRevision(project: TicketID(project.text), id: TicketID(file.attachment.text),
                                          revision: TicketID(file.linkRevision)),
                task: TicketID(task.text), handle: handle, isEarlierFile: false
            )
        case let .earlierFile(boundProject, file) where boundProject == project && file.task == task:
            return FileManageIntent(
                target: DisplayedRevision(project: TicketID(project.text), id: TicketID(file.attachment.text),
                                          revision: TicketID(file.linkRevision)),
                task: TicketID(task.text), handle: handle, isEarlierFile: true
            )
        default:
            return nil
        }
    }

    /// Resolves a handle for `hand_out`. Earlier-file handles are refused by design.
    package func resolveHandOut(project: PageID, handle: TicketHandle) -> HandOutIntent? {
        guard let entry = bindings[handle], entry.generation == generation else { return nil }
        switch entry.binding {
        case let .file(boundProject, file) where boundProject == project:
            let target = DisplayedFileTarget(
                project: TicketID(project.text), task: TicketID(file.task.text),
                attachment: TicketID(file.attachment.text), version: TicketID(file.version),
                digest: TicketID(file.digest)
            )
            return HandOutIntent(handle: handle, target: .file(target))
        case let .link(boundProject, record, link) where boundProject == project:
            return HandOutIntent(handle: handle, target: .link(project: TicketID(project.text),
                                                               record: TicketID(record.text), link: link))
        case .earlierFile, .file, .link:
            return nil
        }
    }

    /// Returns issued 128-bit handles for a displayed ticket or message without mutating any server state.
    package func handlesJSON(project: PageID, task: PageID?, message: PageID?) throws -> String {
        var files: [[String: String]] = []
        var earlier: [[String: String]] = []
        var links: [[String: String]] = []
        if let task, message == nil {
            guard let state = tickets[.init(project, task)] else { throw PageRefusal() }
            files = listedFileHandles(project: project, files: state.files)
            earlier = listedEarlierHandles(project: project, files: state.earlierFiles)
            links = listedLinkHandles(project: project, record: task, links: state.links)
        } else if let message, task == nil {
            guard let state = notes[.init(project, message)] else { throw PageRefusal() }
            files = listedFileHandles(project: project, files: state.files)
            links = listedLinkHandles(project: project, record: message, links: state.links)
        } else {
            throw PageRefusal()
        }
        let payload: [String: Any] = ["files": files, "earlier_files": earlier, "links": links]
        let data = try JSONSerialization.data(withJSONObject: payload, options: [.sortedKeys, .withoutEscapingSlashes])
        return String(decoding: data, as: UTF8.self)
    }

    private func listedFileHandles(project: PageID, files: [PageID: LinkedFile]) -> [[String: String]] {
        files.values.sorted { $0.attachment.text < $1.attachment.text }.compactMap { file in
            let key = fileHandleKey(project: project, file: file)
            return fileHandles[key].map { ["id": file.attachment.text, "handle": $0.rawValue] }
        }
    }

    private func listedEarlierHandles(project: PageID, files: [PageID: EarlierFileRecord]) -> [[String: String]] {
        files.values.sorted { $0.attachment.text < $1.attachment.text }.compactMap { file in
            let key = earlierHandleKey(project: project, file: file)
            return earlierHandles[key].map { ["id": file.attachment.text, "handle": $0.rawValue] }
        }
    }

    private func listedLinkHandles(project: PageID, record: PageID, links: [VerifiedLink]) -> [[String: String]] {
        links.compactMap { link in
            let key = linkHandleKey(project: project, record: record, link: link)
            return linkHandles[key].map { ["url": link.url.absoluteString, "handle": $0.rawValue] }
        }
    }

    mutating func issueHandle(for file: LinkedFile, in project: PageID) {
        let key = fileHandleKey(project: project, file: file)
        let handle = fileHandles[key] ?? randomHandle()
        fileHandles[key] = handle
        bindings[handle] = (generation, .file(project: project, file: file))
    }

    mutating func issueHandle(for file: EarlierFileRecord, in project: PageID) {
        let key = earlierHandleKey(project: project, file: file)
        let handle = earlierHandles[key] ?? randomHandle()
        earlierHandles[key] = handle
        bindings[handle] = (generation, .earlierFile(project: project, file: file))
    }

    mutating func issueHandle(for link: VerifiedLink, record: PageID, in project: PageID) {
        let key = linkHandleKey(project: project, record: record, link: link)
        let handle = linkHandles[key] ?? randomHandle()
        linkHandles[key] = handle
        bindings[handle] = (generation, .link(project: project, record: record, link: link))
    }

    private func fileHandleKey(project: PageID, file: LinkedFile) -> String {
        "\(project.text)\u{0}\(file.task.text)\u{0}\(file.attachment.text)\u{0}\(file.version)\u{0}\(file.digest)\u{0}\(file.linkRevision)"
    }

    private func earlierHandleKey(project: PageID, file: EarlierFileRecord) -> String {
        "\(project.text)\u{0}\(file.task.text)\u{0}\(file.attachment.text)\u{0}\(file.linkRevision)"
    }

    private func linkHandleKey(project: PageID, record: PageID, link: VerifiedLink) -> String {
        "\(project.text)\u{0}\(record.text)\u{0}\(link.url.absoluteString)"
    }

    private func randomHandle() -> TicketHandle {
        var rng = SystemRandomNumberGenerator()
        let high = rng.next()
        let low = rng.next()
        return TicketHandle(String(format: "%016llx%016llx", high, low))
    }

    mutating func upsertTicket(_ summary: PageValue, expectedProject: PageID? = nil, extraLinks: [VerifiedLink] = []) throws {
        guard let project = summary["project_id"].id, let id = summary["id"].id,
              let revision = summary["revision"].text, !revision.isEmpty else { throw PageRefusal() }
        if let expectedProject, project != expectedProject { throw PageRefusal() }
        let recordKey = RecordKey(project, id)
        var state = tickets[recordKey] ?? TicketState(key: summary["key"].text ?? id.text, revision: revision)
        state.key = summary["key"].text ?? state.key
        state.revision = revision
        let reasonLinks = summary["status_reason"].text.map(TicketsLinkScanner.scan) ?? []
        let combined = mergeLinks(state.links, reasonLinks + extraLinks)
        state.links = combined
        tickets[recordKey] = state
        for link in combined { issueHandle(for: link, record: id, in: project) }
    }

    mutating func upsertGroup(_ row: PageValue, kind: TicketGroupKind, expectedProject: PageID) throws {
        guard let project = row["project_id"].id, project == expectedProject,
              let id = row["id"].id, let revision = row["revision"].text, !revision.isEmpty else { throw PageRefusal() }
        let text = [row["purpose"].text, row["brief"].text, row["summary"].text].compactMap { $0 }.joined(separator: "\n")
        let links = TicketsLinkScanner.scan(text)
        let state = GroupState(revision: revision, links: links)
        if kind == .triage { triages[.init(project, id)] = state } else { epics[.init(project, id)] = state }
        for link in links { issueHandle(for: link, record: id, in: project) }
    }

    func mergeLinks(_ existing: [VerifiedLink], _ added: [VerifiedLink]) -> [VerifiedLink] {
        var result = existing
        var seen = Set(existing.map(\.url.absoluteString))
        for link in added where seen.insert(link.url.absoluteString).inserted {
            result.append(link)
        }
        return result
    }
}
