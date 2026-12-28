import ChecklistSharedWeb
import Foundation

/// A surface lives for one DesktopHost view. Two simultaneous reads populate the
/// requests and groups separately. Each new read supersedes its own previous reply.
@MainActor
package final class OverviewSurface: PageSurface {
    package let title = "Overview"
    package private(set) var projects: [PageProject]
    package let start = ["surface": "overview"]
    package let routes = SummaryReads.overviewRoutes
    package let replyFields = SummaryReads.overviewFields
    package let cursorNames = SummaryReads.overviewCursors
    package let requests: [String: PageRequestRule] = [
        "open_project": .init(["project_id"], press: true),
        "open_ticket": .init(["project_id", "task_id"], press: true),
        "open_inbox": .init(optional: ["project_id", "kind", "id", "query"], limits: ["query": 4_000], press: true),
        "begin_digest": .init(optional: ["project_id"]),
        "advance_digest": .init(["visit"], optional: ["project_id"], limits: ["visit": 128]),
        "clear_digest": .init(["visit"], optional: ["project_id"], limits: ["visit": 128], press: true),
    ]
    package var capabilities: [String] { Set(requests.keys).union(["chrome", "place", "native_page"]).sorted() }

    let desk: any OverviewDesk
    private let defaults: UserDefaults
    private let now: @MainActor () -> Date
    private var visit: OverviewVisit?
    private var beginning: UUID?
    private var display = DigestDisplay()
    private var groupRead: UUID?
    private var summaryRead: UUID?
    private var previewRead: UUID?
    private(set) var selection: PageID?
    private(set) var groups = OverviewDeliveredBatch()
    private(set) var summary = OverviewDeliveredBatch()
    private(set) var preview: SummaryRequestKey?
    private(set) var search: String?
    private(set) var generation = UUID()

    package init(projects: [PageProject], desk: any OverviewDesk,
                 defaults: UserDefaults = .standard, now: @escaping @MainActor () -> Date = Date.init) {
        (self.projects, self.desk, self.defaults, self.now) = (projects, desk, defaults, now)
    }

    var projectIDs: Set<PageID> { Set(projects.map { PageID($0.id) }) }

    package func prepare() async { desk.keep(projectIDs) }
    package func lists(_ file: PageFile) -> Bool { false }
    package func classes(of change: PageChange) -> [String] {
        SummaryReads.overviewClasses(family: change.family, kind: change.kind)
    }

    package func scope(to projects: [PageProject]) {
        let before = projectIDs, updated = self.projects != projects
        self.projects = projects
        if before != projectIDs { reset(to: nil) }
        else if updated { invalidateReads() }
        desk.keep(projectIDs)
    }

    package func changed() {
        // Live refresh repeats only the current page. Recheck it against this visit's earlier pages.
        invalidateReads(keepingTrail: true)
        desk.reread()
    }

    package func end() {
        projects = []
        reset(to: nil)
    }

    private func reset(to project: PageID?) {
        selection = project
        visit = nil
        beginning = nil
        invalidateReads()
    }

    private func invalidateReads(keepingTrail: Bool = false) {
        generation = UUID()
        groupRead = nil
        groups = OverviewDeliveredBatch()
        display.loading(continuation: keepingTrail)
        clearSummary()
    }

    private func clearSummary() {
        summaryRead = nil
        summary = OverviewDeliveredBatch()
        search = nil
        previewRead = nil
        preview = nil
    }

    package func accepts(_ address: PageAddress) -> Bool {
        guard !projects.isEmpty, SummaryReads.acceptsOverview(address, allowed: projectIDs) else { return false }
        if address.path.first == "projects" {
            guard summary.requests.contains(where: { $0.project == address.project && $0.id == PageID(address.path[3]) })
            else { return false }
            previewRead = address.readID
            preview = nil
            return true
        }
        if address.path.last == "summary" {
            if selection != address.project { reset(to: address.project) }
            if !(address.query["text"] ?? "").isEmpty { invalidateReads() }
            clearSummary()
            summaryRead = address.readID
            return true
        }
        return acceptGroup(address)
    }

    private func acceptGroup(_ address: PageAddress) -> Bool {
        guard address.project == selection, let visit else { return false }
        if let since = address.query["since"], since != visit.since { return false }
        let surface = address.query["surface"]
        if surface != "overview" || !(search ?? "").isEmpty { clearSummary() }
        generation = UUID()
        groups = OverviewDeliveredBatch()
        groupRead = address.readID
        display.loading(continuation: surface == "completed_since" && address.query["cursor"] != nil)
        return true
    }

    package func delivered(_ reply: PageValue, for address: PageAddress) throws {
        guard !projects.isEmpty, !Task.isCancelled else { throw PageRefusal() }
        switch Optional(address.readID) {
        case groupRead:
            groupRead = nil
            groups = try OverviewValidation.validateOverview(reply, address: address, projects: projects)
            display.record(groups.digest)
        case summaryRead:
            summaryRead = nil
            summary = try OverviewValidation.validateSummary(reply, address: address, allowed: projectIDs)
            let text = address.query["text"] ?? ""
            if text.isEmpty { summary.tickets.removeAll() }
            if reply["tickets_page"]["requests_available"].flag == true { search = text }
        case previewRead:
            previewRead = nil
            let batch = try OverviewValidation.validateRequestPreview(reply, address: address, allowed: projectIDs)
            guard let key = batch.requests.first, summary.requests.contains(key) else { throw PageRefusal() }
            preview = key
        default: throw PageRefusal()
        }
    }

    package func perform(_ request: PageRequest) async throws -> [String: String] {
        guard !projects.isEmpty, !Task.isCancelled else { throw PageRefusal() }
        switch request.kind {
        case "begin_digest": return try await begin(request)
        case "advance_digest", "clear_digest": return try await record(request)
        default: try await navigate(request); return [:]
        }
    }

    private func begin(_ request: PageRequest) async throws -> [String: String] {
        let project = request.fields["project_id"].map(PageID.init)
        guard Set(request.fields.keys).isSubset(of: ["project_id"]),
              project.map(projectIDs.contains) ?? true else { throw PageRefusal() }
        if selection != project || visit != nil { reset(to: project) }
        let stamp = UUID()
        beginning = stamp
        let key = try await desk.digestKey(project: project)
        guard beginning == stamp, !key.isEmpty, !Task.isCancelled else { throw PageRefusal() }
        let current = OverviewVisit(key: key, view: request.view, project: project, now: now(), defaults: defaults)
        visit = current
        return current.reply
    }

    private func verified(_ request: PageRequest, clearing: Bool) throws -> OverviewVisit {
        guard let current = visit, request.view == current.view, request.text("visit") == current.handle,
              Set(request.fields.keys).isSubset(of: ["project_id", "visit"]),
              request.fields["project_id"].map(PageID.init) == current.project,
              clearing ? display.clearable : (display.initial && !current.advanced) else { throw PageRefusal() }
        return current
    }

    package func offer(_ request: PageRequest, reply: @escaping @MainActor @Sendable ([String: String]?) -> Void) {
        guard request.kind == "clear_digest" else {
            offer(request)
            return reply(["offered": "native"])
        }
        guard (try? verified(request, clearing: true)) != nil else { return reply(nil) }
        let stamp = generation
        desk.offerClear { [weak self] confirmed in
            Task { @MainActor [weak self] in
                guard confirmed, let self, self.generation == stamp else { return reply(nil) }
                reply(try? await self.record(request))
            }
        }
    }

    private func record(_ request: PageRequest) async throws -> [String: String] {
        let clearing = request.kind == "clear_digest", stamp = generation
        let current = try verified(request, clearing: clearing)
        let key = try await desk.digestKey(project: current.project)
        guard key == current.key, current.handle == visit?.handle, stamp == generation,
              !Task.isCancelled else { throw PageRefusal() }
        if !clearing {
            guard visit?.advanced == false else { throw PageRefusal() }
            current.record(current.entered, in: defaults)
            visit?.advanced = true
            return [:]
        }
        let time = now()
        current.record(time, in: defaults)
        let next = OverviewVisit(key: key, view: request.view, project: selection, now: time, defaults: defaults)
        invalidateReads()
        visit = next
        return next.reply
    }
}
