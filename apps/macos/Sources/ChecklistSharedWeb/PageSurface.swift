import Foundation

/// What one page of the shared web view may read, ask and hear. A page of another module conforms and is
/// registered from outside. The host checks sender, view, number, kind, fields, address and project first.
/// Nothing that a surface answers can widen that.
@MainActor
package protocol PageSurface: AnyObject, Sendable {
    /// The name of the page for VoiceOver.
    var title: String { get }
    /// At most `PageScope.limit` projects. The host reads this once and then keeps the scope itself.
    var projects: [PageProject] { get }
    /// A trusted installation desk with no project routes or grants.
    var installationOnly: Bool { get }
    /// Installation-wide desks (such as Installation Storage) react to relevant SSE events from any project.
    var observesAllProjects: Bool { get }
    /// The host writes these into the address. A link inside the page never chooses the scope.
    var start: [String: String] { get }
    var capabilities: [String] { get }
    var routes: [PageRoute] { get }
    /// Every field name that may reach the page, at every depth. `task.key` allows `key` only below `task`.
    var replyFields: Set<String> { get }
    /// Names that the service sends and this page has no use for. They stay out too, and the log does not name them.
    var unusedFields: Set<String> { get }
    /// The field of a reply that continues a list, and the query name that takes it: `next_cursor` and `cursor`.
    var cursorNames: [String: String] { get }
    var requests: [String: PageRequestRule] { get }

    /// The page opens and is about to hear its capabilities. A short read that they depend on belongs here: the web view starts beside it.
    func prepare() async
    /// What a route cannot judge, such as one fixed filter.
    func accepts(_ address: PageAddress) -> Bool
    /// Called before the page gets the reply. An error refuses the reply whole.
    func delivered(_ reply: PageValue, for address: PageAddress) throws
    /// Only a file that a delivered reply named.
    func lists(_ file: PageFile) -> Bool
    /// The projections of the page that a change makes old, or none.
    func classes(of change: PageChange) -> [String]
    /// Called while the message arrives. A rule that is `immediate` must be answered here.
    func received(_ request: PageRequest) throws -> [String: String]?
    func perform(_ request: PageRequest) async throws -> [String: String]
    /// The app saw no real press, as with VoiceOver. Offer the same action as a native button, and do nothing else.
    func offer(_ request: PageRequest)
    /// A native confirmation may need to return the actual result. A cancellation refuses the request.
    func offer(_ request: PageRequest, reply: @escaping @MainActor @Sendable ([String: String]?) -> Void)
    /// What the page that follows after a dropped connection may get of this note. The surface builds it anew from IDs, states and
    /// distances that it knows, because the host saves nothing else. Nothing: the note is not kept.
    func kept(of place: PageValue) -> String?
    /// Something that the page shows is old now.
    func changed()
    /// The projects of the window changed, or access to one ended. Drop everything of a project that is not here.
    func scope(to projects: [PageProject])
    func end()
}

package extension PageSurface {
    var installationOnly: Bool { false }
    var observesAllProjects: Bool { false }
    var unusedFields: Set<String> { [] }
    func prepare() async {}
    func accepts(_ address: PageAddress) -> Bool { true }
    func received(_ request: PageRequest) throws -> [String: String]? { nil }
    func offer(_ request: PageRequest) {}
    func offer(_ request: PageRequest, reply: @escaping @MainActor @Sendable ([String: String]?) -> Void) {
        offer(request)
        reply(["offered": "native"])
    }
    func kept(of place: PageValue) -> String? { nil }
    func changed() {}
}

/// All that a surface gets from the app. It reads what this surface has listed, for this view, until its end.
package protocol PageReader: Sendable {
    func read(_ address: PageAddress) async throws -> PageValue
    func bytes(of file: PageFile) async throws -> PageFileHandle
}

/// A surface refuses a reply or a request with this.
package struct PageRefusal: Error {
    package init() {}
}

/// The exact fields of one request, each with its limit in UTF-8 bytes.
package struct PageRequestRule: Sendable {
    let fields: [String: Int]
    let optional: Set<String>
    let press: Bool
    let immediate: Bool

    /// - `optional`: fields that may be missing. They reach the surface as an empty text.
    /// - `limits`: another limit than 8,192 bytes for one of the names.
    /// - `press`: only right after a mouse or key event that the app itself saw.
    /// - `immediate`: answered while the message arrives, also when 32 other requests wait.
    package init(_ names: [String] = [], optional: Set<String> = [], limits: [String: Int] = [:], press: Bool = false,
                 immediate: Bool = false) {
        fields = Dictionary(uniqueKeysWithValues: Set(names).union(optional).map { ($0, limits[$0] ?? 8_192) })
        (self.optional, self.press, self.immediate) = (optional, press, immediate)
    }
}

/// One request that passed its rule. The host fills in the view and the number, so a page cannot claim others.
package struct PageRequest: Sendable {
    package let kind: String
    package let fields: [String: String]
    package let view: UUID
    package let number: Int

    package func text(_ field: String) -> String { fields[field] ?? "" }
}

/// One change of a record in the scope of the page.
package struct PageChange: Sendable {
    package let kind: String
    package let family: String?
    package let project: PageID
}

/// The app fills it. The host has no list of pages.
@MainActor
package final class PageRegistry {
    private var pages: [String: @MainActor (any PageReader) -> any PageSurface] = [:]
    package init() {}

    package func register(_ name: String, _ make: @escaping @MainActor (any PageReader) -> any PageSurface) {
        pages[name] = make
    }

    func page(_ name: String) -> (@MainActor (any PageReader) -> any PageSurface)? { pages[name] }
}
