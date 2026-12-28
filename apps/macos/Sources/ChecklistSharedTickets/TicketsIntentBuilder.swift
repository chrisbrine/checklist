import ChecklistSharedWeb
import ChecklistTicketIntents
import Foundation

/// Translates a validated `PageRequest` into a closed `TicketIntent` checked against `DisplayedTickets`.
enum TicketsIntentBuilder {
    static func build(_ request: PageRequest, shown: DisplayedTickets, projects: Set<PageID>) throws -> TicketIntent {
        if let intent = try buildSelectionOrEdit(request, shown: shown, projects: projects) { return intent }
        if let intent = try buildNoteOrFile(request, shown: shown, projects: projects) { return intent }
        if let intent = try buildWorkflow(request, shown: shown, projects: projects) { return intent }
        return try buildNavigation(request, shown: shown, projects: projects)
    }

    private static func buildSelectionOrEdit(
        _ request: PageRequest, shown: DisplayedTickets, projects: Set<PageID>
    ) throws -> TicketIntent? {
        switch request.kind {
        case "ticket_selection": return try ticketSelection(request, shown: shown, projects: projects)
        case "deselect": return try deselect(request, projects: projects)
        case "ticket_change": return try ticketChange(request, shown: shown, projects: projects)
        case "ticket_form": return try ticketForm(request, shown: shown, projects: projects)
        case "new_ticket": return try newTicket(request, shown: shown, projects: projects)
        case "row_menu": return try rowMenu(request, shown: shown, projects: projects)
        case "copy_text": return try copyText(request, shown: shown, projects: projects)
        default: return nil
        }
    }

    private static func buildNoteOrFile(
        _ request: PageRequest, shown: DisplayedTickets, projects: Set<PageID>
    ) throws -> TicketIntent? {
        switch request.kind {
        case "note": return try note(request, shown: shown, projects: projects)
        case "note_correct": return try noteCorrect(request, shown: shown, projects: projects)
        case "files_add":
            let proj = try project(request, in: projects), task = PageID(request.text("task_id"))
            guard let ticket = shown.ticket(project: proj, id: task) else { throw PageRefusal() }
            return .filesAdd(.init(project: TicketID(proj.text), id: TicketID(task.text), revision: TicketID(ticket.revision)))
        case "file_manage": return try fileManage(request, shown: shown, projects: projects)
        case "file_lookup": return try taskAction(request, shown: shown, projects: projects) { .fileLookup(project: $0, task: $1) }
        case "source_lookup": return try taskAction(request, shown: shown, projects: projects) { .sourceLookup(project: $0, task: $1) }
        case "hand_out": return try handOut(request, shown: shown, projects: projects)
        default: return nil
        }
    }

    static func project(_ request: PageRequest, in projects: Set<PageID>) throws -> PageID {
        let id = PageID(request.text("project_id"))
        guard !id.text.isEmpty, projects.contains(id) else { throw PageRefusal() }
        return id
    }

    private static func deselect(_ request: PageRequest, projects: Set<PageID>) throws -> TicketIntent {
        let raw = request.text("project_id")
        if !raw.isEmpty, !projects.contains(PageID(raw)) { throw PageRefusal() }
        return .deselect
    }

    static func ticketRevision(_ request: PageRequest, shown: DisplayedTickets, projects: Set<PageID>) throws -> DisplayedRevision {
        let proj = try project(request, in: projects), task = PageID(request.text("task_id"))
        let revision = request.text("revision")
        guard !revision.isEmpty, shown.ticket(project: proj, id: task)?.revision == revision else { throw PageRefusal() }
        return DisplayedRevision(project: TicketID(proj.text), id: TicketID(task.text), revision: TicketID(revision))
    }

    private static func ticketSelection(_ request: PageRequest, shown: DisplayedTickets, projects: Set<PageID>) throws -> TicketIntent {
        let proj = try project(request, in: projects), rev = request.text("revision")
        let task = request.text("task_id"), triage = request.text("triage_id")
        guard !rev.isEmpty, task.isEmpty != triage.isEmpty else { throw PageRefusal() }
        if !task.isEmpty {
            guard shown.ticket(project: proj, id: PageID(task))?.revision == rev else { throw PageRefusal() }
            return .ticketSelection(.init(project: TicketID(proj.text), target: .ticket(TicketID(task)), revision: TicketID(rev)))
        }
        guard shown.triageRevision(project: proj, id: PageID(triage)) == rev else { throw PageRefusal() }
        return .ticketSelection(.init(project: TicketID(proj.text), target: .triage(TicketID(triage)), revision: TicketID(rev)))
    }

    private static func ticketChange(_ request: PageRequest, shown: DisplayedTickets, projects: Set<PageID>) throws -> TicketIntent {
        let target = try ticketRevision(request, shown: shown, projects: projects)
        guard let what = TicketChangeField(rawValue: request.text("what")) else { throw PageRefusal() }
        return .ticketChange(.init(target: target, what: what, anchor: try anchor(request.text("anchor"))))
    }

    private static func ticketForm(_ request: PageRequest, shown: DisplayedTickets, projects: Set<PageID>) throws -> TicketIntent {
        let target = try ticketRevision(request, shown: shown, projects: projects)
        guard let form = TicketEditForm(rawValue: request.text("form")) else { throw PageRefusal() }
        return .ticketForm(.init(target: target, form: form))
    }

    private static func newTicket(_ request: PageRequest, shown: DisplayedTickets, projects: Set<PageID>) throws -> TicketIntent {
        let proj = try project(request, in: projects), epic = request.text("epic_id")
        if !epic.isEmpty, shown.epicRevision(project: proj, id: PageID(epic)) == nil { throw PageRefusal() }
        return .newTicket(project: TicketID(proj.text), epic: epic.isEmpty ? nil : TicketID(epic))
    }

    private static func rowMenu(_ request: PageRequest, shown: DisplayedTickets, projects: Set<PageID>) throws -> TicketIntent {
        let proj = try project(request, in: projects), task = PageID(request.text("task_id"))
        guard let info = shown.ticket(project: proj, id: task) else { throw PageRefusal() }
        return .rowMenu(.init(project: TicketID(proj.text), task: TicketID(task.text),
                              key: TicketID(info.key), anchor: try anchor(request.text("anchor"))))
    }

    private static func copyText(_ request: PageRequest, shown: DisplayedTickets, projects: Set<PageID>) throws -> TicketIntent {
        let proj = try project(request, in: projects)
        guard let part = CopyTextPart(rawValue: request.text("part")) else { throw PageRefusal() }
        let task = request.text("task_id"), message = request.text("message_id")
        guard task.isEmpty != message.isEmpty else { throw PageRefusal() }
        if !task.isEmpty {
            guard shown.ticket(project: proj, id: PageID(task)) != nil else { throw PageRefusal() }
            return .copyText(.init(project: TicketID(proj.text), target: .ticket(TicketID(task)), part: part))
        }
        guard shown.hasNote(project: proj, id: PageID(message)) else { throw PageRefusal() }
        return .copyText(.init(project: TicketID(proj.text), target: .message(TicketID(message)), part: part))
    }

    private static func note(_ request: PageRequest, shown: DisplayedTickets, projects: Set<PageID>) throws -> TicketIntent {
        let proj = try project(request, in: projects), task = request.text("task_id"), triage = request.text("triage_id")
        guard task.isEmpty != triage.isEmpty else { throw PageRefusal() }
        if !task.isEmpty {
            guard shown.ticket(project: proj, id: PageID(task)) != nil else { throw PageRefusal() }
            return .note(project: TicketID(proj.text), target: .ticket(TicketID(task)))
        }
        guard shown.triageRevision(project: proj, id: PageID(triage)) != nil else { throw PageRefusal() }
        return .note(project: TicketID(proj.text), target: .triage(TicketID(triage)))
    }

    private static func noteCorrect(_ request: PageRequest, shown: DisplayedTickets, projects: Set<PageID>) throws -> TicketIntent {
        let proj = try project(request, in: projects), message = PageID(request.text("message_id"))
        guard shown.hasNote(project: proj, id: message) else { throw PageRefusal() }
        return .noteCorrect(project: TicketID(proj.text), message: TicketID(message.text))
    }

    private static func taskAction(
        _ request: PageRequest, shown: DisplayedTickets, projects: Set<PageID>,
        make: (TicketID, TicketID) -> TicketIntent
    ) throws -> TicketIntent {
        let proj = try project(request, in: projects), task = PageID(request.text("task_id"))
        guard shown.ticket(project: proj, id: task) != nil else { throw PageRefusal() }
        return make(TicketID(proj.text), TicketID(task.text))
    }

    private static func fileManage(_ request: PageRequest, shown: DisplayedTickets, projects: Set<PageID>) throws -> TicketIntent {
        let proj = try project(request, in: projects), task = PageID(request.text("task_id"))
        let handle = TicketHandle(request.text("handle"))
        guard let intent = shown.resolveFileManage(project: proj, task: task, handle: handle) else { throw PageRefusal() }
        return .fileManage(intent)
    }

    private static func handOut(_ request: PageRequest, shown: DisplayedTickets, projects: Set<PageID>) throws -> TicketIntent {
        let proj = try project(request, in: projects), handle = TicketHandle(request.text("handle"))
        guard let intent = shown.resolveHandOut(project: proj, handle: handle) else { throw PageRefusal() }
        return .handOut(intent)
    }
}
