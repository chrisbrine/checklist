import ChecklistSharedWeb
import ChecklistTicketIntents
import Foundation

extension TicketsIntentBuilder {
    static func buildWorkflow(
        _ request: PageRequest, shown: DisplayedTickets, projects: Set<PageID>
    ) throws -> TicketIntent? {
        switch request.kind {
        case "group_form": return try groupForm(request, shown: shown, projects: projects)
        case "bulk_form": return try bulkForm(request, shown: shown, projects: projects)
        case "work_form": return try workForm(request, shown: shown, projects: projects)
        case "review_form": return try reviewForm(request, shown: shown, projects: projects)
        case "handoff_form": return try handoffForm(request, shown: shown, projects: projects)
        default: return nil
        }
    }

    static func buildNavigation(
        _ request: PageRequest, shown: DisplayedTickets, projects: Set<PageID>
    ) throws -> TicketIntent {
        switch request.kind {
        case "open_request": return try openRequest(request, shown: shown, projects: projects)
        case "open_project": return .openProject(TicketID(try project(request, in: projects).text))
        case "native_sheet": return try nativeSheet(request, in: projects)
        case "native_page": return try nativePage(request, in: projects)
        case "view": return try viewUpdate(request, projects: projects)
        case "saved_view": return try savedView(request, projects: projects)
        default: throw PageRefusal()
        }
    }

    static func anchor(_ raw: String) throws -> TicketAnchor {
        if raw.isEmpty { return TicketAnchor(x: 0, y: 0, width: 0, height: 0) }
        guard let obj = try? JSONSerialization.jsonObject(with: Data(raw.utf8)) as? [String: Any],
              Set(obj.keys) == ["x", "y", "width", "height"],
              let x = finiteNumber(obj["x"]), let y = finiteNumber(obj["y"]),
              let w = finiteNumber(obj["width"]), let h = finiteNumber(obj["height"]),
              (-10_000.0...20_000.0).contains(x), (-10_000.0...20_000.0).contains(y),
              (0.0...10_000.0).contains(w), (0.0...10_000.0).contains(h) else { throw PageRefusal() }
        return TicketAnchor(x: Int(x.rounded()), y: Int(y.rounded()), width: Int(w.rounded()), height: Int(h.rounded()))
    }

    private static func finiteNumber(_ raw: Any?) -> Double? {
        guard let number = raw as? NSNumber, CFGetTypeID(number) != CFBooleanGetTypeID() else { return nil }
        let value = number.doubleValue
        return value.isFinite ? value : nil
    }

    private static func groupForm(_ request: PageRequest, shown: DisplayedTickets, projects: Set<PageID>) throws -> TicketIntent {
        let proj = try project(request, in: projects)
        guard let group = TicketGroupKind(rawValue: request.text("group")),
              let form = GroupEditForm(rawValue: request.text("form")) else { throw PageRefusal() }
        let id = request.text("group_id"), rev = request.text("revision")
        if form == .new {
            guard id.isEmpty else { throw PageRefusal() }
            return .groupForm(.init(project: TicketID(proj.text), group: group, groupID: nil, revision: nil, form: form))
        }
        guard !id.isEmpty, !rev.isEmpty else { throw PageRefusal() }
        let known = group == .triage ? shown.triageRevision(project: proj, id: PageID(id)) : shown.epicRevision(project: proj, id: PageID(id))
        guard known == rev else { throw PageRefusal() }
        return .groupForm(.init(project: TicketID(proj.text), group: group, groupID: TicketID(id), revision: TicketID(rev), form: form))
    }

    private static func bulkForm(_ request: PageRequest, shown: DisplayedTickets, projects: Set<PageID>) throws -> TicketIntent {
        let proj = try project(request, in: projects)
        guard let change = BulkChangeKind(rawValue: request.text("change")) else { throw PageRefusal() }
        let raw = request.text("task_ids")
        if change == .undo || change == .recover {
            guard raw.isEmpty else { throw PageRefusal() }
            return .bulkForm(.init(project: TicketID(proj.text), change: change, targets: []))
        }
        guard let ids = try? JSONDecoder().decode([String].self, from: Data(raw.utf8)),
              (1...200).contains(ids.count), Set(ids.map(PageID.init)).count == ids.count else { throw PageRefusal() }
        let targets: [DisplayedRevision] = try ids.map { id in
            guard let info = shown.ticket(project: proj, id: PageID(id)) else { throw PageRefusal() }
            return DisplayedRevision(project: TicketID(proj.text), id: TicketID(id), revision: TicketID(info.revision))
        }
        return .bulkForm(.init(project: TicketID(proj.text), change: change, targets: targets))
    }

    private static func workForm(_ request: PageRequest, shown: DisplayedTickets, projects: Set<PageID>) throws -> TicketIntent {
        let target = try ticketRevision(request, shown: shown, projects: projects)
        guard let form = WorkEditForm(rawValue: request.text("form")) else { throw PageRefusal() }
        return .workForm(.init(target: target, form: form))
    }

    private static func reviewForm(_ request: PageRequest, shown: DisplayedTickets, projects: Set<PageID>) throws -> TicketIntent {
        let proj = try project(request, in: projects), task = PageID(request.text("task_id"))
        guard shown.ticket(project: proj, id: task) != nil,
              let form = ReviewEditForm(rawValue: request.text("form")) else { throw PageRefusal() }
        let targets = [request.text("target_id"), request.text("request_id"), request.text("finding_id")].filter { !$0.isEmpty }
        guard targets.count <= 1 else { throw PageRefusal() }
        let target = targets.first ?? ""
        if !target.isEmpty, !shown.hasReviewTarget(project: proj, task: task, target: PageID(target)) { throw PageRefusal() }
        return .reviewForm(.init(project: TicketID(proj.text), task: TicketID(task.text),
                                 form: form, targetID: target.isEmpty ? nil : TicketID(target)))
    }

    private static func handoffForm(_ request: PageRequest, shown: DisplayedTickets, projects: Set<PageID>) throws -> TicketIntent {
        let proj = try project(request, in: projects), task = PageID(request.text("task_id"))
        guard shown.ticket(project: proj, id: task) != nil,
              let form = HandoffEditForm(rawValue: request.text("form")) else { throw PageRefusal() }
        return .handoffForm(.init(project: TicketID(proj.text), task: TicketID(task.text), form: form))
    }

    private static func openRequest(_ request: PageRequest, shown: DisplayedTickets, projects: Set<PageID>) throws -> TicketIntent {
        let proj = try project(request, in: projects), reqID = PageID(request.text("request_id"))
        guard shown.hasRequest(project: proj, request: reqID) else { throw PageRefusal() }
        return .openRequest(project: TicketID(proj.text), request: TicketID(reqID.text))
    }

    private static func nativeSheet(_ request: PageRequest, in projects: Set<PageID>) throws -> TicketIntent {
        let proj = try project(request, in: projects)
        guard let sheet = NativeTicketSheet(rawValue: request.text("sheet")) else { throw PageRefusal() }
        return .nativeSheet(project: TicketID(proj.text), sheet: sheet)
    }

    private static func savedView(_ request: PageRequest, projects: Set<PageID>) throws -> TicketIntent {
        guard let action = SavedViewAction(rawValue: request.text("form")) else { throw PageRefusal() }
        let rawProject = request.text("project_id")
        if !rawProject.isEmpty, !projects.contains(PageID(rawProject)) { throw PageRefusal() }
        let rawID = request.text("id"), rawName = request.text("name")
        if rawName.count > 80 { throw PageRefusal() }
        return .savedView(.init(
            action: action,
            project: rawProject.isEmpty ? nil : TicketID(rawProject),
            id: rawID.isEmpty ? nil : TicketID(rawID),
            name: rawName.isEmpty ? nil : rawName
        ))
    }

    private static func nativePage(_ request: PageRequest, in projects: Set<PageID>) throws -> TicketIntent {
        let rawProject = request.text("project_id")
        if !rawProject.isEmpty, !projects.contains(PageID(rawProject)) { throw PageRefusal() }
        let rawPage = request.text("page")
        if !rawPage.isEmpty, !["tickets", "epics"].contains(rawPage) { throw PageRefusal() }
        return .nativePage
    }

    private static func viewUpdate(_ request: PageRequest, projects: Set<PageID>) throws -> TicketIntent {
        let rawProject = request.text("project_id")
        if !rawProject.isEmpty, !projects.contains(PageID(rawProject)) { throw PageRefusal() }
        let rawQuery = request.text("query")
        var query = rawQuery.isEmpty ? TicketQuery() : try parseQuery(rawQuery, projects: projects)
        if !rawProject.isEmpty {
            let scoped = TicketID(rawProject)
            if let existing = query.project, existing != scoped { throw PageRefusal() }
            query.project = scoped
        }
        let opened = try parseOpened(request.text("open"), projects: projects)
        return .view(query: query, opened: opened)
    }

    private static func parseQuery(_ raw: String, projects: Set<PageID>) throws -> TicketQuery {
        guard let obj = try? JSONSerialization.jsonObject(with: Data(raw.utf8)) as? [String: Any] else { throw PageRefusal() }
        var result = TicketQuery()
        try applyScopeFields(obj, to: &result, projects: projects)
        applyFilterFields(obj, to: &result)
        return result
    }

    private static func applyScopeFields(_ obj: [String: Any], to result: inout TicketQuery, projects: Set<PageID>) throws {
        if let project = obj["project"] as? String, !project.isEmpty {
            guard projects.contains(PageID(project)) else { throw PageRefusal() }
            result.project = TicketID(project)
        }
        if let search = obj["search"] as? String, search.utf8.count <= 4_000 { result.search = search }
        if let surface = (obj["surface"] as? String).flatMap(TicketSurfaceMode.init(rawValue:)) { result.surface = surface }
        if let status = obj["status"] as? String, !status.isEmpty { result.status = TicketID(status) }
        if let group = (obj["grouping"] as? String).flatMap(TicketGroupingMode.init(rawValue:)) { result.grouping = group }
        if let order = (obj["order"] as? String).flatMap(TicketOrderMode.init(rawValue:)) { result.order = order }
    }

    private static func applyFilterFields(_ obj: [String: Any], to result: inout TicketQuery) {
        if let mode = (obj["tag_mode"] as? String).flatMap(TicketTagMatchMode.init(rawValue:)) { result.tagMode = mode }
        if let tags = obj["tag_ids"] as? [String], tags.count <= 64 { result.tagIDs = tags.map(TicketID.init) }
        result.epic = nonEmptyID(obj["epic"])
        result.triage = nonEmptyID(obj["triage"])
        result.plannedAssignee = nonEmptyID(obj["planned_assignee"])
        result.actualAssignee = nonEmptyID(obj["actual_assignee"])
    }

    private static func nonEmptyID(_ raw: Any?) -> TicketID? {
        (raw as? String).flatMap { $0.isEmpty ? nil : TicketID($0) }
    }

    private static func parseOpened(_ raw: String, projects: Set<PageID>) throws -> [OpenedRecord] {
        guard !raw.isEmpty else { return [] }
        guard let list = try? JSONSerialization.jsonObject(with: Data(raw.utf8)) as? [[String: String]],
              list.count <= 16 else { throw PageRefusal() }
        return try list.map { entry in
            guard let proj = entry["project"], projects.contains(PageID(proj)),
                  let id = entry["id"], !id.isEmpty,
                  let kindText = entry["kind"], let kind = OpenedRecordKind(rawValue: kindText) else { throw PageRefusal() }
            return OpenedRecord(project: TicketID(proj), id: TicketID(id), kind: kind)
        }
    }
}
