import ChecklistSharedWeb
import Foundation

extension DisplayedPeople {
    mutating func record(_ reply: PageValue, for address: PageAddress, projects: Set<PageID>) throws {
        if address.path.count == 3, address.path[0] == "agents", address.path[2] == "received",
           let messageID = address.query["message_id"] {
            try validatePlainText(reply, address: address, messageID: PageID(messageID), projects: projects)
            return
        }
        var staged = DisplayedPeople()
        if address.path == ["agents", "roster"] {
            try stageRoster(reply, address: address, projects: projects, into: &staged)
        } else if address.path == ["agents"] {
            try stageSessions(reply, address: address, projects: projects, into: &staged)
        } else if address.path.count == 3, address.path[0] == "agents", address.path[2] == "received" {
            try stageReceived(reply, address: address, projects: projects, into: &staged)
        } else {
            throw PageRefusal()
        }
        try install(staged, for: address, more: reply["has_more"].flag == true)
    }

    private func validatePlainText(
        _ reply: PageValue,
        address: PageAddress,
        messageID: PageID,
        projects: Set<PageID>
    ) throws {
        guard reply.text != nil,
              let project = address.project,
              projects.contains(project),
              hasMessage(messageID, session: PageID(address.path[1]), project: project)
        else { throw PageRefusal() }
    }

    private func stageRoster(
        _ reply: PageValue,
        address: PageAddress,
        projects: Set<PageID>,
        into staged: inout DisplayedPeople
    ) throws {
        let rows = try validatedPageRows(reply, expectedProject: address.project, expectedParent: nil)
        var seen = Set<ScopedKey>()
        for row in rows {
            let key = try parseComputer(row, addressProject: address.project, projects: projects, into: &staged)
            guard seen.insert(key).inserted else { throw PageRefusal() }
        }
    }

    private func parseComputer(
        _ row: PageValue,
        addressProject: PageID?,
        projects: Set<PageID>,
        into staged: inout DisplayedPeople
    ) throws -> ScopedKey {
        guard row.names.isSubset(of: PeopleReads.computerFields), let project = row["project_id"].id,
              projects.contains(project),
              addressProject == nil || addressProject == project,
              let id = row["id"].validID,
              let label = row["label"].text, !label.isEmpty,
              let count = PeopleReads.decimalCount(row["session_count"].text)
        else { throw PageRefusal() }
        let source = try parseNameSource(row["name_source"])
        let sessions = row["sessions"].rows
        guard UInt64(sessions.count) <= count else { throw PageRefusal() }
        let key = ScopedKey(project: project, id: id)
        staged.computers[key] = ComputerRecord(label: label, nameSource: source, partial: UInt64(sessions.count) < count)
        try stageEmbeddedSessions(sessions, computer: key, projects: projects, into: &staged)
        return key
    }

    private func stageEmbeddedSessions(
        _ rows: [PageValue],
        computer: ScopedKey,
        projects: Set<PageID>,
        into staged: inout DisplayedPeople
    ) throws {
        guard rows.count <= PeopleReads.maxRows else { throw PageRefusal() }
        var seen = Set<ScopedKey>()
        for session in rows {
            let key = try parseAgent(
                session,
                expectedProject: computer.project,
                expectedMachine: computer.id,
                projects: projects,
                into: &staged
            )
            guard seen.insert(key).inserted else { throw PageRefusal() }
        }
    }

    private func stageSessions(
        _ reply: PageValue,
        address: PageAddress,
        projects: Set<PageID>,
        into staged: inout DisplayedPeople
    ) throws {
        let rows = try validatedPageRows(reply, expectedProject: address.project, expectedParent: nil)
        let expectedMachine = address.query["machine_id"].map(PageID.init)
        var seen = Set<ScopedKey>()
        for row in rows {
            let key = try parseAgent(
                row,
                expectedProject: address.project,
                expectedMachine: expectedMachine,
                projects: projects,
                into: &staged
            )
            guard seen.insert(key).inserted else { throw PageRefusal() }
            staged.sessions[key]?.fromList = true
        }
    }

    private func parseAgent(
        _ row: PageValue,
        expectedProject: PageID?,
        expectedMachine: PageID?,
        projects: Set<PageID>,
        into staged: inout DisplayedPeople
    ) throws -> ScopedKey {
        guard row.names.isSubset(of: PeopleReads.sessionFields), let project = row["project_id"].id,
              projects.contains(project),
              expectedProject == nil || expectedProject == project,
              let id = row["id"].validID,
              let label = row["label"].text, !label.isEmpty,
              let lifecycle = row["lifecycle"].text, row["lifecycle"].validID != nil
        else { throw PageRefusal() }
        let machine = try parseAgentMachine(row["machine_id"], expected: expectedMachine)
        try validateAgentDetails(row)
        let key = ScopedKey(project: project, id: id)
        guard staged.sessions[key] == nil else { throw PageRefusal() }
        var record = SessionRecord(
            label: label,
            machine: machine,
            isCurrent: Self.currentLifecycles.contains(lifecycle)
        )
        try stageWorkItems(row["work"].rows, ownerProject: project, into: &record)
        staged.sessions[key] = record
        return key
    }

    private func validateAgentDetails(_ row: PageValue) throws {
        guard row["provider"].validID != nil, row["role"].validID != nil,
              let observation = row["observation"].text, Self.observations.contains(observation)
        else { throw PageRefusal() }
        try validateOptionalActivity(row["activity"])
        let stated = row["stated_role"]
        if !PeopleReads.isAbsent(stated) {
            guard stated.names.isSubset(of: PeopleReads.statedFields), stated["role"].validID != nil,
                  stated["stated_at"].text != "" else { throw PageRefusal() }
        }
    }

    private func parseAgentMachine(_ value: PageValue, expected: PageID?) throws -> PageID? {
        let machine: PageID?
        if PeopleReads.isAbsent(value) {
            machine = nil
        } else if let id = value.validID {
            machine = id
        } else {
            throw PageRefusal()
        }
        guard let expected else { return machine }
        if expected == Self.unknownMachine {
            guard machine == nil || machine == Self.unknownMachine else { throw PageRefusal() }
        } else {
            guard machine == expected else { throw PageRefusal() }
        }
        return machine
    }

    private func validateOptionalActivity(_ value: PageValue) throws {
        if PeopleReads.isAbsent(value) { return }
        guard let text = value.text, Self.activities.contains(text) else { throw PageRefusal() }
    }

    private func stageWorkItems(_ rows: [PageValue], ownerProject: PageID, into record: inout SessionRecord) throws {
        guard rows.count <= PeopleReads.maxRows else { throw PageRefusal() }
        for item in rows {
            guard let kind = item["kind"].text, kind == "ticket" || kind == "triage",
                  item["project_id"].id == ownerProject, let id = item["id"].validID
            else { throw PageRefusal() }
            try validateWork(item)
            let inserted = kind == "triage" ? record.triages.insert(id).inserted : record.tickets.insert(id).inserted
            guard inserted else { throw PageRefusal() }
        }
    }

    private func validateWork(_ item: PageValue) throws {
        guard item.names.isSubset(of: PeopleReads.workFields),
              item["key"].validID != nil, item["state"].validID != nil,
              let title = item["title"].text, !title.isEmpty,
              let role = item["role"].text, Self.workRoles.contains(role)
        else { throw PageRefusal() }
    }

    private func stageReceived(
        _ reply: PageValue,
        address: PageAddress,
        projects: Set<PageID>,
        into staged: inout DisplayedPeople
    ) throws {
        guard let project = address.project, projects.contains(project) else { throw PageRefusal() }
        let session = PageID(address.path[1])
        let rows = try validatedPageRows(reply, expectedProject: project, expectedParent: session)
        var seen = Set<PageID>()
        var panel = ReceivedPanel(recipient: ScopedKey(project: project, id: session))
        for row in rows {
            guard let id = row["id"].validID, seen.insert(id).inserted,
                  row["project_id"].id == project, row["session_id"].id == session,
                  let message = row["message_id"].validID else { throw PageRefusal() }
            try validateDelivery(row)
            panel.messages.insert(message)
            try stageReceivedTicket(row, into: &panel)
        }
        panel.next = reply["next_cursor"].text
        staged.panel = panel
    }

    private func validateDelivery(_ row: PageValue) throws {
        guard row.names.isSubset(of: PeopleReads.receivedFields),
              row["sender"].text != nil, row["origin"].validID != nil,
              row["kind"].validID != nil, row["delivery_state"].validID != nil,
              row["created_at"].validID != nil,
              validPreview(row) else { throw PageRefusal() }
    }

    private func validPreview(_ row: PageValue) -> Bool {
        guard let preview = row["text_preview"].text, let truncated = row["truncated"].flag,
              preview.unicodeScalars.count <= Self.maxPreviewScalars,
              !truncated || preview.unicodeScalars.count == Self.maxPreviewScalars
        else { return false }
        return true
    }

    private func stageReceivedTicket(_ row: PageValue, into panel: inout ReceivedPanel) throws {
        if PeopleReads.isAbsent(row["task_id"]) {
            guard PeopleReads.isAbsent(row["task_key"]),
                  PeopleReads.isAbsent(row["task_title"]),
                  PeopleReads.isAbsent(row["status_category"])
            else { throw PageRefusal() }
            return
        }
        guard let taskID = row["task_id"].validID else { throw PageRefusal() }
        let open = Self.openCategories.contains(row["status_category"].text ?? "")
        panel.tickets[taskID] = open && panel.tickets[taskID] != false
    }

    private func validatedPageRows(
        _ reply: PageValue,
        expectedProject: PageID?,
        expectedParent: PageID?
    ) throws -> [PageValue] {
        guard reply.names.isSubset(of: PeopleReads.pageFields), reply.names.contains("rows"),
              reply["schema_version"].number == 1,
              reply["project_id"].id == expectedProject,
              reply["parent_id"].id == expectedParent
        else { throw PageRefusal() }
        let rows = reply["rows"].rows
        guard PeopleReads.validPagination(reply: reply, rowCount: rows.count) else { throw PageRefusal() }
        return rows
    }

    private func parseNameSource(_ value: PageValue) throws -> PeopleNameSource {
        if PeopleReads.isAbsent(value) { return .unknown }
        guard let text = value.text, let source = PeopleNameSource(rawValue: text) else { throw PageRefusal() }
        return source
    }
}
