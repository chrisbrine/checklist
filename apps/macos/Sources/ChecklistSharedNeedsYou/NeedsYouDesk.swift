import ChecklistSharedWeb
import Foundation

/// One request of one project. The same ID in two projects names two requests.
package struct NeedsYouRequest: Hashable, Sendable {
    package let project: PageID
    package let id: PageID
    package init(project: PageID, id: PageID) { (self.project, self.id) = (project, id) }
}

/// What a reader saw: the revision of the request and the one of its form, as the replies write them.
package struct NeedsYouVersions: Equatable, Sendable {
    package let revision: String
    package let form: String
    package init(revision: String, form: String) { (self.revision, self.form) = (revision, form) }
}

/// Who changed the draft. The host fills in both parts, so a page cannot write as another one.
package struct NeedsYouSource: Hashable, Sendable {
    package let view: UUID
    package let sequence: Int
}

package enum NeedsYouChange: Equatable, Sendable {
    case text(String)
    case options([String])
}

/// What the app says about one change: `held` in memory, `saved` on the disk, or `unsaved` with the reason `full` or `disk`.
package struct NeedsYouReceipt: Equatable, Sendable {
    package let version: Int
    package let state: String
    package let reason: String?
    package init(version: Int, state: String, reason: String?) { (self.version, self.state, self.reason) = (version, state, reason) }
}

/// One file as a reply named it. The app looks for exactly this one in its own read.
package struct NeedsYouFile: Hashable, Sendable {
    package let ticket: PageID
    package let attachment: PageID
    package let version: String
    package let digest: String

    init?(_ row: PageValue) {
        guard row["kept"].flag == true, let ticket = row["task_id"].id, let id = row["attachment_id"].id,
              let version = row["version"].text, let digest = row["sha256"].text else { return nil }
        (self.ticket, attachment, self.version, self.digest) = (ticket, id, version, digest)
    }

    func matches(_ file: PageFile) -> Bool {
        file.attachment?.ticket == ticket && file.attachment?.id == attachment && file.version == version && file.digest == digest
    }
}

package enum NeedsYouFileAction: Equatable, Sendable {
    /// Without a number the Finder panel opens. With one, a file beside the list is taken over.
    case choose(Int?), remove(Int), check(Int), relink(Int)
}

/// What the page needs from the app's own desk, in values of the shared module. Only the app can count a look, build an answer or send one.
@MainActor
package protocol NeedsYouDesk: AnyObject {
    /// A random value for what the strip shows now, or nothing. Each change of that makes a new one.
    var presentation: String? { get }
    /// The present draft, in the shape that the page reads.
    var draft: String { get }

    /// The native lists that have something to show: `approval` and `media_receipts`.
    func sheets() async -> Set<String>
    /// The app reads the request itself and shows it on the strip, but only in the versions that the page shows.
    func select(_ request: NeedsYouRequest, at versions: NeedsYouVersions) async throws
    /// The window may read only these projects now. The strip, a selection under way and the drafts of all others go.
    func keep(_ projects: Set<PageID>)
    func deselect()
    /// Something that the page shows changed. The strip needs a read from after that too.
    func reread()
    /// Takes the value over before it returns. Nothing: the app refused it.
    func edit(_ field: String, _ change: NeedsYouChange, from source: NeedsYouSource, seen: Int) -> NeedsYouReceipt?
    func file(_ action: NeedsYouFileAction, field: String, from source: NeedsYouSource, seen: Int) throws
    /// One file, or the present one beside an earlier one.
    func look(at files: [NeedsYouFile]) throws
    func openTicket(_ ticket: PageID, in project: PageID)
    func openProject(_ project: PageID)
    func openSheet(_ name: String)
    /// VoiceOver pressed a button of the page, so the app saw no event. It shows the same action as a button of its own.
    func offer(_ title: String, _ action: @escaping @MainActor () -> Void)
}
