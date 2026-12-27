import ChecklistSharedWeb
import ChecklistTicketIntents
import Foundation

extension DisplayedTickets {
    /// Records every validated entity, file, earlier file, and link delivered for `address`.
    /// Refuses any reply whose project or parent ID disagrees with the requested address.
    package mutating func record(_ reply: PageValue, for address: PageAddress) throws {
        let path = address.path
        if isTicketListPath(path) {
            return try recordTicketPage(reply, expectedProject: address.project)
        }
        guard path.first == "projects", let project = address.project, path.count >= 3 else { return }
        try recordProjectSubroute(reply, path: path, query: address.query, project: project)
    }

    private func isTicketListPath(_ path: [String]) -> Bool {
        path == ["tickets"] || (path.count == 3 && path[0] == "projects" && path[2] == "tickets")
    }

    private mutating func recordProjectSubroute(
        _ reply: PageValue, path: [String], query: [String: String], project: PageID
    ) throws {
        switch path[2] {
        case "triages": try recordTriages(reply, path: path, project: project)
        case "epics": try recordEpics(reply, project: project)
        case "batches": try recordBatchDetail(reply, path: path, project: project)
        case "history": try recordHistory(reply, query: query, project: project)
        case "tickets": try recordTicketSubroute(reply, path: path, project: project)
        case "messages": try recordMessageSubroute(reply, path: path, project: project)
        default: break
        }
    }

    private mutating func recordTicketPage(_ reply: PageValue, expectedProject: PageID?) throws {
        let page = reply["tickets_page"]
        if let expectedProject, let pageProject = page["project_id"].id, pageProject != expectedProject {
            throw PageRefusal()
        }
        for unit in page["units"].rows {
            if unit["ticket"].id != nil || unit["ticket"]["id"].id != nil {
                try upsertTicket(unit["ticket"], expectedProject: expectedProject)
            } else if unit["triage"]["id"].id != nil {
                let triage = unit["triage"]
                guard let project = triage["project_id"].id else { throw PageRefusal() }
                if let expectedProject, project != expectedProject { throw PageRefusal() }
                try upsertGroup(triage, kind: .triage, expectedProject: project)
            }
        }
    }

    private mutating func recordTriages(_ reply: PageValue, path: [String], project: PageID) throws {
        if path.count == 3 {
            if reply["triage"]["id"].id != nil {
                try upsertGroup(reply["triage"], kind: .triage, expectedProject: project)
                for row in reply["rows"].rows { try upsertTicket(row, expectedProject: project) }
            } else {
                for row in reply["rows"].rows { try upsertGroup(row, kind: .triage, expectedProject: project) }
            }
            return
        }
        guard path.count == 5, reply["project_id"].id == project, reply["parent_id"].id == PageID(path[3]) else {
            throw PageRefusal()
        }
        if path[4] == "batches" {
            for row in reply["rows"].rows {
                guard row["project_id"].id == project, let id = row["id"].id else { throw PageRefusal() }
                batches.insert(.init(project, id))
            }
        }
    }

    private mutating func recordEpics(_ reply: PageValue, project: PageID) throws {
        for row in reply["rows"].rows { try upsertGroup(row, kind: .epic, expectedProject: project) }
    }

    private mutating func recordBatchDetail(_ reply: PageValue, path: [String], project: PageID) throws {
        guard path.count == 4 else { return }
        let summary = reply["item"]["summary"]
        guard summary["project_id"].id == project, summary["id"].id == PageID(path[3]) else { throw PageRefusal() }
        batches.insert(.init(project, PageID(path[3])))
    }

    private mutating func recordHistory(_ reply: PageValue, query: [String: String], project: PageID) throws {
        let task = query["task_id"].map(PageID.init), triage = query["triage_id"].map(PageID.init)
        for row in reply["rows"].rows {
            guard row["project_id"].id == project, let id = row["id"].id else { throw PageRefusal() }
            if row["kind"].text == "message" {
                let links = row["text_preview"].text.map(TicketsLinkScanner.scan) ?? []
                var state = notes[.init(project, id)] ?? NoteState(parentTask: task, parentTriage: triage)
                state.links = mergeLinks(state.links, links)
                notes[.init(project, id)] = state
                for link in state.links { issueHandle(for: link, record: id, in: project) }
            }
        }
    }

    private mutating func recordTicketSubroute(_ reply: PageValue, path: [String], project: PageID) throws {
        guard path.count >= 4 else { return }
        let task = PageID(path[3])
        if path.count == 4 { return try recordTicketDetail(reply["item"], project: project, task: task) }
        switch path[4] {
        case "attachments": try recordAttachments(reply, project: project, task: task)
        case "earlier-files": try recordEarlierFiles(reply, project: project, task: task)
        case "review": try recordReview(reply, project: project, task: task)
        case "requests": try recordRequests(reply, project: project, task: task)
        case "submissions": try recordSubmissions(reply, path: path, project: project, task: task)
        default: break
        }
    }

    private mutating func recordTicketDetail(_ item: PageValue, project: PageID, task: PageID) throws {
        let summary = item["summary"]
        guard summary["project_id"].id == project, summary["id"].id == task else { throw PageRefusal() }
        var texts = [item["brief"].text].compactMap { $0 }
        texts += item["acceptance"].rows.compactMap { $0["text"].text }
        let links = TicketsLinkScanner.scan(texts.joined(separator: "\n"))
        try upsertTicket(summary, expectedProject: project, extraLinks: links)
        if let firstRequest = item["step"]["first_request_id"].id {
            tickets[.init(project, task)]?.requests.insert(firstRequest)
        }
    }

    private mutating func recordAttachments(_ reply: PageValue, project: PageID, task: PageID) throws {
        guard reply["project_id"].id == project, reply["parent_id"].id == task else { throw PageRefusal() }
        var state = tickets[.init(project, task)] ?? TicketState(key: task.text, revision: "0")
        for row in reply["rows"].rows {
            guard row["project_id"].id == project, row["task_id"].id == task,
                  let id = row["id"].id, let version = row["version"].text,
                  let digest = row["sha256"].text else { continue }
            let file = LinkedFile(
                task: task, attachment: id, version: version, digest: digest,
                previewVersion: row["preview"]["version"].text, previewDigest: row["preview"]["sha256"].text,
                linkRevision: row["revision"].text ?? version
            )
            state.files[id] = file
            issueHandle(for: file, in: project)
        }
        tickets[.init(project, task)] = state
    }

    private mutating func recordEarlierFiles(_ reply: PageValue, project: PageID, task: PageID) throws {
        guard reply["project_id"].id == project, reply["parent_id"].id == task else { throw PageRefusal() }
        var state = tickets[.init(project, task)] ?? TicketState(key: task.text, revision: "0")
        for row in reply["rows"].rows {
            guard row["project_id"].id == project, row["task_id"].id == task,
                  let id = row["id"].id, let linkRev = row["revision"].text else { throw PageRefusal() }
            let record = EarlierFileRecord(task: task, attachment: id, linkRevision: linkRev)
            state.earlierFiles[id] = record
            issueHandle(for: record, in: project)
        }
        tickets[.init(project, task)] = state
    }

    private mutating func recordReview(_ reply: PageValue, project: PageID, task: PageID) throws {
        guard reply["project_id"].id == project, reply["parent_id"].id == task else { throw PageRefusal() }
        var state = tickets[.init(project, task)] ?? TicketState(key: task.text, revision: "0")
        for row in reply["rows"].rows {
            guard row["project_id"].id == project, row["task_id"].id == task, let id = row["id"].id else { throw PageRefusal() }
            if row["kind"].text == "finding" {
                state.findings.insert(id)
                if let request = row["request_id"].id { state.reviewRequests.insert(request) }
            } else {
                state.reviewRequests.insert(id)
            }
            let text = [row["text"].text, row["rationale"].text, row["report"].text].compactMap { $0 }.joined(separator: "\n")
            let links = TicketsLinkScanner.scan(text)
            state.links = mergeLinks(state.links, links)
            for link in links { issueHandle(for: link, record: task, in: project) }
        }
        tickets[.init(project, task)] = state
    }

    private mutating func recordRequests(_ reply: PageValue, project: PageID, task: PageID) throws {
        guard reply["project_id"].id == project, reply["parent_id"].id == task else { throw PageRefusal() }
        var state = tickets[.init(project, task)] ?? TicketState(key: task.text, revision: "0")
        for row in reply["rows"].rows {
            guard row["project_id"].id == project, let id = row["id"].id else { throw PageRefusal() }
            state.requests.insert(id)
        }
        tickets[.init(project, task)] = state
    }

    private mutating func recordSubmissions(_ reply: PageValue, path: [String], project: PageID, task: PageID) throws {
        guard path.count == 6 else { return }
        let item = reply["item"]
        guard item["summary"]["project_id"].id == project, item["summary"]["task_id"].id == task,
              item["summary"]["id"].id == PageID(path[5]) else { throw PageRefusal() }
        let pointers = item["files"].rows + item["playtest"]["files"].rows
        var state = tickets[.init(project, task)] ?? TicketState(key: task.text, revision: "0")
        for pointer in pointers {
            guard let id = pointer["attachment_id"].id, let version = pointer["version"].text,
                  let digest = pointer["sha256"].text else { continue }
            let file = LinkedFile(task: task, attachment: id, version: version, digest: digest,
                                  previewVersion: nil, previewDigest: nil, linkRevision: version)
            state.files[id] = file
            issueHandle(for: file, in: project)
        }
        tickets[.init(project, task)] = state
    }

    private mutating func recordMessageSubroute(_ reply: PageValue, path: [String], project: PageID) throws {
        guard path.count == 4 else { return }
        let item = reply["item"], id = PageID(path[3])
        guard item["project_id"].id == project, item["id"].id == id,
              let parent = item["parent"].text, let parentID = item["parent_id"].id else { throw PageRefusal() }
        let parentTask = parent == "ticket" ? parentID : nil
        let parentTriage = parent == "triage" ? parentID : nil
        var texts = [item["text"].text].compactMap { $0 }
        texts += item["revisions"].rows.compactMap { $0["text"].text }
        var state = notes[.init(project, id)] ?? NoteState(parentTask: parentTask, parentTriage: parentTriage)
        state.links = mergeLinks(state.links, TicketsLinkScanner.scan(texts.joined(separator: "\n")))
        if let parentTask {
            recordNoteFiles(item["files"].rows, parentTask: parentTask, project: project, into: &state)
        }
        notes[.init(project, id)] = state
        for link in state.links { issueHandle(for: link, record: id, in: project) }
    }

    private mutating func recordNoteFiles(
        _ rows: [PageValue], parentTask: PageID, project: PageID, into state: inout NoteState
    ) {
        for pointer in rows {
            guard let fileID = pointer["attachment_id"].id, let version = pointer["version"].text,
                  let digest = pointer["sha256"].text else { continue }
            let file = LinkedFile(task: parentTask, attachment: fileID, version: version, digest: digest,
                                  previewVersion: nil, previewDigest: nil, linkRevision: version)
            state.files[fileID] = file
            issueHandle(for: file, in: project)
        }
    }
}
