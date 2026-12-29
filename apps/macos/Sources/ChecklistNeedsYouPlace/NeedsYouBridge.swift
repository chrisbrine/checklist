import AppKit
import ChecklistEvidence
import ChecklistFileReferences
import ChecklistNeedsYou
import ChecklistOwner
import ChecklistSharedNeedsYou
import ChecklistSharedWeb
import ChecklistTransport
import Observation

/// The desk of the shared page. It alone knows both sides: values for the page, and the desk and strip of the app.
@MainActor @Observable
final class NeedsYouBridge: NeedsYouDesk {
    struct Links {
        let ticket: (WatchID) -> Void
        let project: (String) -> Void
        let sheet: (String) -> Void
    }

    private let client: ChecklistClient
    private let visit: NeedsYouVisit
    private let links: Links
    let commands = PageCommands(hasSearch: true)
    private(set) var session: AnswerSession?
    /// What VoiceOver asked for while the strip has no place for it.
    var offered: NeedsYouOffer?
    private var drafts: [RequestTarget] = []
    /// The projects of the window, or nothing before the page opened.
    private var scope: Set<PageID>?
    /// What the page showed when it got the strip.
    private var agreed: NeedsYouVersions?
    @ObservationIgnored private var wanted: NeedsYouRequest?
    /// The Finder panel. Tests override `pick` (legacy URL copy) or `pickChoice` (copy vs keep on Mac).
    @ObservationIgnored var pick: (@MainActor (NSWindow?) async -> URL?)? = nil
    @ObservationIgnored var pickChoice: @MainActor (FileChoicePolicy, NSWindow?) async -> FileChoiceResult? = FileChoicePanel.choose
    @ObservationIgnored var pickRelink: @MainActor (String, LocalReferenceKind, NSWindow?) async -> URL? = FileChoicePanel.relink
    @ObservationIgnored var fileProofSigner: any FileProofSigning = MacHostFileProofSigner()

    init(_ client: ChecklistClient, visit: NeedsYouVisit, links: Links) { (self.client, self.visit, self.links) = (client, visit, links) }

    private var desk: RequestDesk? { session?.desk }
    var presentation: String? { desk?.presentation }

    /// A key approval has no record that could make its row, so its list is never offered.
    func sheets() async -> Set<String> {
        guard let receipts = try? await MediaDecisionHistory.entries(using: client) else { return [] }
        let visible = receipts.contains { entry in
            guard let project = entry.id.project else { return false }
            return scope?.contains(PageID(project)) == true
        }
        return visible ? ["media_receipts"] : []
    }

    /// The strip stands only on the versions that the page shows. Another one is read again there first, and nothing can be edited
    /// before. The project, or another selection, can have ended this one during each read.
    func select(_ request: NeedsYouRequest, at versions: NeedsYouVersions) async throws {
        (wanted, offered) = (request, nil)
        if desk?.target.shared != request { session = nil }
        let next = RequestDesk.of(client, request.target)
        while try await !isRead(next), wanted == request { try Task.checkCancellation() }
        if wanted == request, next.changed, let revision = Int64(versions.revision), let form = Int64(versions.form) {
            try await next.showNewVersion(revision: revision, form: form)
        }
        guard wanted == request else { throw CancellationError() }
        guard next.versions == versions, !next.changed else {
            commands.ask(.refresh)
            throw WatchIssue.changed
        }
        agreed = versions
        if desk !== next { session = connected(next) }
        visit.opened(next)
        await readDrafts()
    }

    /// A live change can begin a newer read of the same desk. Then only that one counts, and a selection asks again.
    private func isRead(_ desk: RequestDesk) async throws -> Bool {
        do { try await desk.open(); return true } catch is CancellationError { return false }
    }

    func deselect() { (wanted, session, offered) = (nil, nil, nil) }

    func keep(_ projects: Set<PageID>) {
        (scope, offered) = (projects, nil)
        visit.keep(projects)
        if let wanted, !projects.contains(wanted.project) { self.wanted = nil }
        if let desk, !projects.contains(desk.target.shared.project) { session = nil }
    }

    /// While the page still shows the version before "Show the new version" on the strip: the call that brings it along.
    var ahead: String? { desk.flatMap { $0.versions?.form == agreed?.form ? nil : NeedsYouCall.open($0.target.shared).json } }

    func reread() {
        guard let desk else { return }
        Task { try? await desk.open(); await readDrafts() }
    }

    private func connected(_ desk: RequestDesk) -> AnswerSession {
        let session = AnswerSession(desk: desk)
        session.didSend = { [weak self, weak desk] leaves in
            // The reply can be late. The owner may have opened another request since then, or type somewhere: the strip has no field while it sends.
            guard leaves, let self, let desk, let current = self.session, current.desk === desk else { return }
            commands.ask(.move, "1", isQuiet: current.isTyping)
        }
        session.move = { [weak self] in self?.commands.ask(.move, String($0)) }
        session.showField = { [weak self] in self?.commands.ask(.showField, NeedsYouCall.text($0)) }
        session.openProject = { [links] in links.project(desk.target.project.rawValue) }
        return session
    }

    func openTicket(_ ticket: PageID, in project: PageID) { links.ticket(WatchID(project.text, ticket.text)) }
    func openProject(_ project: PageID) { links.project(project.text) }
    func openSheet(_ name: String) { links.sheet(name) }
    func offer(_ title: String, _ action: @escaping @MainActor () -> Void) {
        if let session, session.takesOffers { session.offer(title, action: action) }
        else { offered = NeedsYouOffer(title: title, action: action) }
    }

    func look(at files: [NeedsYouFile]) throws {
        guard let desk else { throw WatchIssue.missing }
        let known = desk.evidence
        let places = files.compactMap { file in
            known.firstIndex {
                $0.attachment.opaqueID == file.attachment.text.opaqueID && $0.ticket.id.opaqueID == file.ticket.text.opaqueID &&
                    $0.objectVersion.map(String.init) == file.version && $0.sha256 == file.digest
            }
        }
        guard places.count == files.count else { throw WatchIssue.missing }
        desk.look(at: places)
    }
}

/// The draft: what the page changes, and what it is told.
extension NeedsYouBridge {
    func edit(_ field: String, _ change: NeedsYouChange, from source: NeedsYouSource, seen: Int) -> NeedsYouReceipt? {
        guard let desk else { return nil }
        let before = desk.projection.fields[field.opaqueID]
        if case .text(let text) = change, let before, let second = before.second, seen == before.version,
           let first = before.value.string ?? before.value["text"].string, [first, second].contains(where: { $0.opaqueID == text.opaqueID }) {
            // Somebody who has seen both texts chose one of them.
            desk.resolve(field, seen: seen, useSecond: text.opaqueID != first.opaqueID)
            return receipt(desk.projection, field)
        }
        let value: WatchValue = switch change {
        case .text(let text): .string(text)
        case .options(let ids): .array(ids.map { .string($0) })
        }
        guard desk.edit(field, value, from: .init(view: source.view, sequence: source.sequence), seen: seen).accepted else { return nil }
        return receipt(desk.projection, field)
    }

    private func receipt(_ told: DraftProjection, _ field: String) -> NeedsYouReceipt? {
        told.fields[field.opaqueID].map { .init(version: $0.version, state: $0.state.rawValue, reason: told.reason) }
    }

    func readDrafts() async { drafts = await RequestDesk.drafts(client) }

    var draft: String {
        guard let desk else { return "{}" }
        let told = desk.projection
        var draft = NeedsYouDraft(presentation: desk.presentation, drafts: drafts.map(\.shared).filter { scope?.contains($0.project) ?? true })
        for (id, field) in told.fields {
            let own = field.value["text"].string ?? "", ids = field.value["selections"].array.compactMap(\.string)
            draft.add(id.rawValue, field.value.string.map { .text($0) } ?? .choice(ids, own: own), second: field.second,
                      receipt: .init(version: field.version, state: field.state.rawValue, reason: told.reason))
            let mapFile: (DraftFile) -> NeedsYouDraft.File = {
                .init(name: $0.name, size: $0.size, isReference: $0.isReference, isDirectory: $0.isDirectory)
            }
            draft.add(id.rawValue, seen: field.filesSeen, added: field.files.map(mapFile),
                      beside: field.beside.map(mapFile), unsure: field.pending.map(mapFile))
        }
        return draft.json
    }
}

extension RequestTarget {
    var shared: NeedsYouRequest { .init(project: PageID(project.rawValue), id: PageID(request.rawValue)) }
}

extension NeedsYouRequest {
    var target: RequestTarget { .init(project: project.text.opaqueID, request: id.text.opaqueID) }
}

extension RequestDesk {
    var versions: NeedsYouVersions? { revision.flatMap { revision in formRevision.map { .init(revision: String(revision), form: String($0)) } } }
}

/// Files of an answer. The page names a place in the list that it was told, and the desk checks who changed the list since.
extension NeedsYouBridge {
    func file(_ action: NeedsYouFileAction, field: String, from source: NeedsYouSource, seen: Int) throws {
        guard let desk, let told = desk.projection.fields[field.opaqueID] else { throw WatchIssue.missing }
        let source = DraftSource(view: source.view, sequence: source.sequence), added = told.files.count, beside = told.beside.count
        switch action {
        case .choose(nil): choose(field, note: try desk.beginFiles(field, from: source, filesSeen: seen), on: desk)
        case .choose(let place?): try desk.settleFile(place - added, in: field, from: source, filesSeen: seen, use: true)
        case .remove(let place) where place < added: try desk.remove(place, in: field, from: source, filesSeen: seen)
        case .remove(let place): try desk.settleFile(place - added, in: field, from: source, filesSeen: seen, use: false)
        case .check(let place):
            attempt { _ = try await desk.checkUpload(place - added - beside, in: field, from: source, filesSeen: seen) }
        case .relink(let place):
            guard place < added, told.files[place].isReference else { throw WatchIssue.changed }
            relinkFile(at: place, in: field, from: source, filesSeen: seen)
        }
    }

    private func choose(_ field: String, note: FileNote, on desk: RequestDesk) {
        attempt { [weak self] in
            guard let self else { return }
            if let pick {
                guard let file = await pick(commands.window) else { return desk.cancelFiles(note) }
                _ = try await desk.attach(file, note)
                return
            }
            let policy = desk.fileChoicePolicy(for: field) ?? FileChoicePolicy(questionKind: "file")
            guard let choice = await pickChoice(policy, commands.window) else { return desk.cancelFiles(note) }
            _ = try await desk.attach(choice, note, signer: fileProofSigner)
        }
    }

    func relinkFile(at index: Int, in field: String, from source: DraftSource, filesSeen: Int) {
        guard let desk, let told = desk.projection.fields[field.opaqueID],
              told.files.indices.contains(index), told.files[index].isReference else { return }
        let file = told.files[index]
        let kind: LocalReferenceKind = file.isDirectory ? .directory : .file
        attempt { [weak self] in
            guard let self, let url = await pickRelink(file.name, kind, commands.window) else { return }
            _ = try await desk.relink(
                .init(fileIndex: index, field: field, targetURL: url, source: source, filesSeen: filesSeen),
                signer: fileProofSigner
            )
        }
    }

    /// An upload can end long after the press. What became of it stands in the draft, and a refusal beside the page.
    private func attempt(_ work: @escaping @MainActor () async throws -> Void) {
        Task {
            do { try await work() }
            catch { if !(error is CancellationError) { visit.notice = (error as? FileReferenceError)?.userMessage ?? ownerIssue(error) } }
        }
    }
}
