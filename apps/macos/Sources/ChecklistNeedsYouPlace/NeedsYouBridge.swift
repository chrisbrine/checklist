import AppKit
import ChecklistEvidence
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
    private var drafts: [RequestTarget] = []
    @ObservationIgnored private var wanted: NeedsYouRequest?
    /// The Finder panel. A test answers in its place.
    @ObservationIgnored var pick: @MainActor (NSWindow?) async -> URL? = NeedsYouBridge.finder

    init(_ client: ChecklistClient, visit: NeedsYouVisit, links: Links) { (self.client, self.visit, self.links) = (client, visit, links) }

    private var desk: RequestDesk? { session?.desk }
    var presentation: String? { desk?.presentation }

    /// A key approval has no record that could make its row, so its list is never offered.
    func sheets() async -> Set<String> {
        (try? await MediaDecisionHistory.entries(using: client))?.isEmpty == false ? ["media_receipts"] : []
    }

    func select(_ request: NeedsYouRequest) async throws {
        wanted = request
        let next = RequestDesk.of(client, RequestTarget(project: request.project.text.opaqueID, request: request.id.text.opaqueID))
        try await next.open()
        guard wanted == request else { throw CancellationError() }
        if desk !== next { session = connected(next) }
        visit.opened(next)
        await readDrafts()
    }

    func deselect() { (wanted, session) = (nil, nil) }

    /// Something about a request changed. The strip then stands on a read from after that.
    func reread() {
        guard let desk else { return }
        Task { try? await desk.open(); await readDrafts() }
    }

    private func connected(_ desk: RequestDesk) -> AnswerSession {
        let session = AnswerSession(desk: desk)
        session.didSend = { [weak self] leaves in if leaves { self?.commands.ask(.move, "1") } }
        session.move = { [weak self] in self?.commands.ask(.move, String($0)) }
        session.showField = { [weak self] in self?.commands.ask(.showField, NeedsYouCall.text($0)) }
        session.openProject = { [links] in links.project(desk.target.project.rawValue) }
        return session
    }

    func openTicket(_ ticket: PageID, in project: PageID) { links.ticket(WatchID(project.text, ticket.text)) }
    func openProject(_ project: PageID) { links.project(project.text) }
    func openSheet(_ name: String) { links.sheet(name) }
    func offer(_ title: String, _ action: @escaping @MainActor () -> Void) { session?.offer(title, action: action) }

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
        var draft = NeedsYouDraft(presentation: desk.presentation, drafts: drafts.map(\.shared))
        for (id, field) in told.fields {
            let own = field.value["text"].string ?? "", ids = field.value["selections"].array.compactMap(\.string)
            draft.add(id.rawValue, field.value.string.map { .text($0) } ?? .choice(ids, own: own), second: field.second,
                      receipt: .init(version: field.version, state: field.state.rawValue, reason: told.reason))
            draft.add(id.rawValue, seen: field.filesSeen, added: field.files.map { ($0.name, $0.size) },
                      beside: field.beside.map { ($0.name, $0.size) }, unsure: field.pending.map { ($0.name, $0.size) })
        }
        return draft.json
    }
}

extension RequestTarget {
    var shared: NeedsYouRequest { .init(project: PageID(project.rawValue), id: PageID(request.rawValue)) }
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
        }
    }

    private func choose(_ field: String, note: FileNote, on desk: RequestDesk) {
        attempt { [weak self] in
            guard let self, let file = await pick(commands.window) else { return desk.cancelFiles(note) }
            _ = try await desk.attach(file, note)
        }
    }

    /// An upload can end long after the press. What became of it stands in the draft, and a refusal beside the page.
    private func attempt(_ work: @escaping @MainActor () async throws -> Void) {
        Task { do { try await work() } catch { if !(error is CancellationError) { visit.notice = ownerIssue(error) } } }
    }

    static func finder(_ window: NSWindow?) async -> URL? {
        let panel = NSOpenPanel()
        (panel.canChooseDirectories, panel.allowsMultipleSelection) = (false, false)
        panel.prompt = "Choose"
        let answer = if let window { await panel.beginSheetModal(for: window) } else { await panel.begin() }
        return answer == .OK ? panel.url : nil
    }
}
