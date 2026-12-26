import ChecklistTransport
import Foundation
@testable import ChecklistSharedWeb

/// The tests of Media review were written before the host had surfaces. They build and read it as before, and
/// Media review is now the registered surface behind it.
typealias DesktopProject = PageProject

extension PageProject {
    func bootstrap(sequence: Int?) throws -> Wire { try PageScope([self]).bootstrap(sequence: sequence) }

    @MainActor func capabilities(view: String, selection: String, place: String) -> Wire {
        let surface = MediaSurface(project: self, selection: selection)
        return PageRules(surface).opening(view: view, place: place, capabilities: surface.capabilities)
    }
}

extension DesktopHost {
    convenience init(bundle: WebBundle, project: PageProject, selection: String = "",
                     fetch: @escaping @Sendable (ProjectionQuery) async throws -> (Data, String?),
                     load: @escaping DesktopFiles.Loader) {
        self.init(bundle: bundle, source: PageSource(fetch: fetch, load: load)) { _ in
            MediaSurface(project: project, selection: selection)
        }
        media.showNative = { [weak self] in self?.showNative() }
    }

    var media: MediaSurface { surface as! MediaSurface }
    var project: PageProject { media.project }
    var selection: String { media.selection }
    var sheet: (MediaSheet) -> Void {
        get { media.sheet }
        set { media.sheet = newValue }
    }
    var proposal: (StripSelection) -> Void {
        get { media.proposal }
        set { media.proposal = newValue }
    }
}

extension DesktopReads {
    @MainActor init(project: PageProject, view: String,
                    fetch: @escaping @Sendable (ProjectionQuery) async throws -> (Data, String?)) {
        let surface = MediaSurface(project: project)
        self.init(surface: surface, rules: PageRules(surface), scope: PageScope([project]), view: view,
                  source: PageSource(fetch: fetch, load: { _, _ in throw WatchIssue.denied }))
    }

    nonisolated var media: DisplayedMedia {
        get async { await (surface as! MediaSurface).displayed.media }
    }
}

extension DesktopStream {
    convenience init(project: String) {
        let project = PageProject(id: project, name: "Project")
        self.init(scope: PageScope([project])) { MediaSurface(project: project).classes(of: $0) }
    }
}

extension DesktopRequest {
    init(_ body: Any, view: String, after previous: Int) throws {
        try self.init(body, view: view, after: previous, rules: MediaSurface.requests)
    }
}

extension DesktopProjection {
    init() { self.init(fields: MediaSurface.fields, cursorNames: MediaSurface.cursorNames) }

    mutating func project(_ data: Data, query: ProjectionQuery) throws -> WatchValue {
        try project(data, query: query, owners: [owner(query.projectID)], epoch: 0)
    }

    func resolve(_ route: NativeProjection.Route) throws -> [URLQueryItem] { try resolve(route, epoch: 0) }

    private func owner(_ id: String?) throws -> OpaqueID {
        guard let id else { throw WatchIssue.missing }
        return id.opaqueID
    }
}

/// Every read of the browser, as one page could list them, with the checks of Media review.
extension NativeProjection {
    private static let browser: [PageRoute] = {
        let text = PageRule.text(16_384), id = PageRule.id
        let list: [String: PageRule] = ["limit": .number(1...50), "cursor": .cursor, "text": text]
        let scope: [String: PageRule] = ["project_id": .project], root = "projects/{project}"
        return [
            PageRoute("workspace/bootstrap"), PageRoute("projects"), PageRoute("tickets", query: list), PageRoute(root),
            PageRoute(root + "/tickets", query: list), PageRoute(root + "/triages", query: ["triage_id": id]),
            PageRoute(root + "/epics"), PageRoute(root + "/policy"), PageRoute(root + "/taxonomy"),
            PageRoute(root + "/history", query: ["task_id": id]), PageRoute(root + "/requests/{id}"), PageRoute(root + "/tickets/{id}"),
            PageRoute("workspace", query: scope.merging(["surface": .words(["requests"])]) { $1 }),
            PageRoute("agents", query: scope.merging(["machine_id": id]) { $1 }), PageRoute("agents/roster", query: scope),
            PageRoute("agents/{id}/received", query: scope),
            PageRoute("agents/{id}/received", query: scope.merging(["message_id": id]) { $1 }, plainText: true),
        ] + ["attempts", "review", "relations", "attachments"].map { PageRoute(root + "/tickets/{id}/" + $0) } + MediaRead.routes
    }()

    static func route(_ path: String) throws -> Route {
        let route = try route(path, in: browser)
        guard MediaRead.accepts(PageAddress(path, route: route)) else { throw ClientError.refused(status: 400, code: "INVALID_INPUT") }
        return route
    }
}
