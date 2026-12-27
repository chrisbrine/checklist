import ChecklistSharedWeb
import Foundation

extension OverviewSurface {
    private enum Destination {
        case project(PageID)
        case ticket(SummaryScopedKey)
        case request(SummaryRequestKey)
        case list(PageID?, String?)

        var label: String {
            switch self {
            case .project: "Open project"
            case .ticket: "Open ticket"
            case .request, .list: "Open Needs You"
            }
        }
    }

    private func destination(_ request: PageRequest) throws -> Destination {
        let fields = Set(request.fields.keys), project = request.fields["project_id"].map(PageID.init)
        switch request.kind {
        case "open_project":
            guard fields == ["project_id"], let project, groups.projects.contains(project) else { throw PageRefusal() }
            return .project(project)
        case "open_ticket":
            guard fields == ["project_id", "task_id"], let project else { throw PageRefusal() }
            let key = SummaryScopedKey(project: project, id: PageID(request.text("task_id")))
            guard groups.tickets.contains(key) || summary.tickets.contains(key) else { throw PageRefusal() }
            return .ticket(key)
        case "open_inbox": return try inbox(request, fields: fields, project: project)
        default: throw PageRefusal()
        }
    }

    private func inbox(_ request: PageRequest, fields: Set<String>, project: PageID?) throws -> Destination {
        if fields.isSubset(of: ["project_id", "query"]) {
            guard project == selection, let search, search.utf8.elementsEqual(request.text("query").utf8)
            else { throw PageRefusal() }
            return .list(project, search.isEmpty ? nil : search)
        }
        guard fields == ["project_id", "kind", "id"], let project, let preview,
              preview == SummaryRequestKey(project: project, kind: request.text("kind"), id: PageID(request.text("id")))
        else { throw PageRefusal() }
        return .request(preview)
    }

    private func validate(_ target: Destination) async -> Bool {
        switch target {
        case .project(let project), .list(let project?, _): await desk.validateProject(project)
        case .ticket(let key): await desk.validateTicket(key.id, in: key.project)
        case .request(let key): await desk.validateRequest(project: key.project, kind: key.kind, id: key.id)
        case .list(nil, _): (try? await desk.digestKey(project: nil))?.isEmpty == false
        }
    }

    func navigate(_ request: PageRequest) async throws {
        let stamp = generation
        let valid = try await validate(destination(request))
        guard valid, generation == stamp, !Task.isCancelled else { throw PageRefusal() }
        switch try destination(request) {
        case .project(let project): desk.openProject(project)
        case .ticket(let key): desk.openTicket(key.id, in: key.project)
        case .request(let key): desk.openInbox(project: key.project, kind: key.kind, id: key.id, query: nil)
        case .list(let project, let query): desk.openInbox(project: project, kind: nil, id: nil, query: query)
        }
    }

    package func offer(_ request: PageRequest) {
        // Clear must return a new visit to the page. An offer alone never changes the preference.
        guard let target = try? destination(request) else { return }
        let stamp = generation
        desk.offer(target.label) { [weak self] in
            Task { @MainActor [weak self] in
                guard let self, generation == stamp else { return }
                try? await navigate(request)
            }
        }
    }

    package func kept(of place: PageValue) -> String? {
        guard !projects.isEmpty, !place.names.isEmpty else { return nil }
        var result = ["project": selection?.text ?? ""]
        if let group = place["group"].text, SummaryReads.groupOrder.contains(group) { result["group"] = group }
        return SummaryReads.canonicalJSON(result)
    }
}
