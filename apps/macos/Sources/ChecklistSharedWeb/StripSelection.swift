import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import WebKit

/// The page proposes a row only. All choices, notes and advice are native.
struct StripSelection: Equatable {
    let project: String
    let round: String
    let item: String
    let target: String
    let revision: Int64
    let header: WatchValue
    let result: WatchValue
    let nextRound: WatchValue?

    init(_ fields: [String: String], media: DisplayedMedia, project: String) throws {
        let (round, item) = try media.selection(fields)
        guard let item, let row = media.item(item.opaqueID), let target = fields["target"],
              let revision = fields["revision"], let number = Int64(revision), number > 0,
              row.revision == revision, row.target == target.opaqueID else { throw WatchIssue.denied }
        (self.project, self.round, self.item) = (project, round, item)
        (self.target, self.revision, header, result) = (target, number, media.header, media.result)
        nextRound = media.waitingRounds.first { $0["id"].string.opaqueID != round.opaqueID }
    }

    func sameRound(as other: Self) -> Bool {
        project.opaqueID == other.project.opaqueID && round.opaqueID == other.round.opaqueID &&
            header["state"].string == "open"
    }

    func matches(_ review: MediaReview) -> Bool {
        review.entry.id.project.opaqueID == project.opaqueID && review.roundID.opaqueID == round.opaqueID &&
            review.entry.id.id.opaqueID == item.opaqueID && review.targetID.opaqueID == target.opaqueID &&
            review.itemRevision == revision && review.state == header["state"].string &&
            String(review.roundRevision) == header["revision"].string
    }
}

/// Invalidated synchronously on a change of selection, scope or displayed intent.
/// The transport checks it on its own actor immediately before using the signer.
final class StripPermission: @unchecked Sendable {
    private let lock = NSLock()
    private var valid = true
    let scope: InstallationScope
    init(_ scope: InstallationScope) { self.scope = scope }
    func revoke() { lock.withLock { valid = false } }
    func check(_ current: InstallationScope) throws {
        guard current == scope, lock.withLock({ valid }) else { throw WatchIssue.changed }
    }
}

@MainActor @Observable final class StripSession {
    private(set) var card: StripCard?
    private(set) var notice: String?
    var advance = true
    var shortcuts = true
    var previous: StripReceipt?
    var hovering = false
    var closedRound: String?
    @ObservationIgnored weak var pendingReceipt: StripCard?
    private(set) var selected: StripSelection?
    private(set) var sight = StripSight()
    /// Rises with everything that the owner does in the page. Only a word that answers the newest number says how the page is now.
    @ObservationIgnored var inputs = 0
    @ObservationIgnored private var answered = 0
    var isStale: Bool { answered != inputs }
    @ObservationIgnored var asking: Task<Void, Never>?
    private var generation = UUID()
    weak var page: WKWebView?
    private var reading: Task<Void, Never>?
    var present: (MediaSheet) -> Void = { _ in }
    var refreshed: () -> Void = {}

    func clear() {
        closedRound = nil
        previous = nil
        pendingReceipt = nil
        generation = UUID()
        reading?.cancel()
        card?.close()
        card = nil
        notice = nil
        selected = nil
    }

    /// The page is gone, and with it all that it said.
    func end() {
        clear()
        asking?.cancel()
        asking = nil
        inputs = 0
        look(StripSight(), answering: "0")
    }

    func look(_ next: StripSight, answering number: String?) {
        answered = number.flatMap { Int($0) } ?? -1
        if sight != next { sight = next }
    }

    /// The next take is on its way into the strip. Until then the strip keeps its height, so that the page does not move.
    var isChecking: Bool { card.map { $0.review == nil && $0.state.isReading } ?? (notice == Self.checking) }
    static let checking = "Checking the selected item…"

    func willSelect(_ fields: [String: String]) {
        guard let active = card else { return }
        if fields["item"].opaqueID != active.selection.item.opaqueID ||
            fields["round"].opaqueID != active.selection.round.opaqueID ||
            fields["target"].opaqueID != active.selection.target.opaqueID ||
            fields["revision"] != String(active.selection.revision) { active.invalidate() }
    }

    /// A page request can open an inspector. Only verified native viewing adds credit.
    func inspect(_ originals: [DesktopOriginal]) -> Bool {
        guard let card, let review = card.review, !originals.isEmpty,
              originals.allSatisfy({ $0.belongs(to: review) }) else { return false }
        card.invalidate()
        card.inspecting = true
        return true
    }

    func change() {
        card?.invalidate()
        card?.desk.follow()
    }

    private func select(_ next: StripSelection, client: ChecklistClient) {
        let sent = pendingReceipt, receipt = previous
        clear()
        if let sent, sent.client === client, next.sameRound(as: sent.selection) { pendingReceipt = sent }
        if let receipt, receipt.matches(next, client) { previous = receipt }
        selected = next
    }

    func propose(_ next: StripSelection, client: ChecklistClient) {
        guard selected != next else { return }
        select(next, client: client)
        guard next.header["type_retired"].bool != true, ["draft", "open"].contains(next.header["state"].string) else {
            if next.header["state"].string == "closed" { closedRound = next.round }
            notice = "This round is closed. Its decisions stay as they are."
            return
        }
        let token = generation
        notice = Self.checking
        reading = Task {
            do {
                let scope = try await client.currentProjectScope(next.project)
                guard token == generation else { return }
                if previous?.scope != scope { previous = nil }
                let opened = StripCard(next, client: client, scope: scope)
                opened.session = self
                card = opened
                notice = nil
            } catch { if token == generation { notice = "Access changed. Reopen this project." } }
        }
    }

    func refresh() {
        refreshed()
        page?.evaluateJavaScript("window.__checklistPage?.refresh()")
    }

    func openNext(_ selection: StripSelection) {
        guard card?.selection == selection else { return }
        guard let round = selection.nextRound?["id"].string else {
            present(.round(.successor, selection.round, nil))
            return
        }
        card?.invalidate()
        page?.callAsyncJavaScript("""
            const place = new URLSearchParams({project, tab: "media", round})
            history.replaceState(null, "", "#" + place)
            window.dispatchEvent(new HashChangeEvent("hashchange"))
            """, arguments: ["project": selection.project, "round": round], in: nil, in: .page, completionHandler: nil)
    }

    func move(_ step: Int) { page?.evaluateJavaScript("window.__checklistPage?.move(\(step))") }
}

private extension DesktopOriginal {
    func belongs(to review: MediaReview) -> Bool {
        guard let key, key.example == nil, case let .media(round, item, target, reference) = key.source,
              project == review.entry.id.project.opaqueID, round == review.roundID.opaqueID,
              item == review.entry.id.id.opaqueID, target == review.targetID.opaqueID else { return false }
        return review.evidence.contains {
            $0.reference == reference && $0.objectVersion == key.version && $0.sha256 == key.digest
        }
    }
}

enum StripText {
    static func plain(_ text: String) -> String {
        let clean = text.unicodeScalars.filter { !$0.properties.isBidiControl }
        return String(String.UnicodeScalarView(clean.map { $0.properties.isWhitespace ? " " : $0 }))
    }

    static func noteIssue(_ text: String) -> String? {
        guard MediaDecisionStep.note(text, for: "accepted") != nil else { return nil }
        return "Shorten the decision note to 4,000 characters."
    }

    static func pick(_ number: Int, name: String) -> String {
        plain(name) == "Candidate \(number)" ? "Pick \(number)" : "Pick \(number) " + quoted(name)
    }

    static func quoted(_ name: String) -> String { "“" + plain(name) + "”" }

    /// Who gave the advice, and what a flag asks for. The Keep button names an accepted choice.
    static func attribution(_ advice: MediaSuggestion, in item: WatchValue) -> String {
        let row = item["agent_suggestions"].array.first { $0["id"].string == advice.id }
        let name = plain(row?["author_display"].string ?? "").trimmingCharacters(in: .whitespaces)
        // The server has no name for a worker and says so with these words.
        let who = (name.isEmpty || name == "Recorded worker" ? "an agent" : name) + (row?["source"].string == "check" ? ", from checks" : "")
        return advice.disposition == "accepted" ? "Suggested by " + who : verb(advice.disposition) + " · " + who
    }

    static func verb(_ value: String) -> String {
        ["accepted": "Accept", "changes_requested": "Changes requested", "needs_look": "Needs look",
         "excluded": "Exclude", "withdrawn": "Withdrawn"][value] ?? "Decision"
    }

    static func overflow(_ text: String, width: CGFloat, lines: Int = 4) -> Bool {
        let font = NSFont.systemFont(ofSize: 13)
        let size = (text as NSString).boundingRect(with: CGSize(width: max(1, width - 18), height: .infinity),
            options: [.usesLineFragmentOrigin, .usesFontLeading], attributes: [.font: font])
        let single = ("Ag" as NSString).size(withAttributes: [.font: font])
        return size.height > ceil(single.height) * CGFloat(lines) ||
            text.split(separator: "\n", omittingEmptySubsequences: false).count > lines
    }
}
