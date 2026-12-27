import ChecklistSharedWeb
import ChecklistTicketIntents
import Foundation

extension DisplayedTickets {
    private static let maxNoteBytes = 8_000
    private static let validSegments: Set<String> = ["ticket", "notes", "files", "work", "tickets", "batches", "history"]

    /// Rebuilds the tickets place note strictly from known IDs and closed enums.
    /// Emits the exact unified JSON schema shared with `apps/web/ticket-intents.js` (`readTicketsPlace`/`writeTicketsPlace`).
    /// Never retains search text or arbitrary page strings.
    package func keptNote(of place: PageValue, in projects: Set<PageID>) -> String? {
        guard !place.names.isEmpty, place["kind"].text == nil || place["kind"].text == "tickets" else { return nil }
        var body = basePlaceBody(place, projects: projects)
        body["openTriages"] = openTriages(place, in: projects).map { ["project": $0.project.rawValue, "id": $0.id.rawValue] }
        body["anchors"] = validAnchors(place["anchors"].rows, projects: projects)
        if let open = validOpenRecord(place["open"], projects: projects) { body["open"] = open }
        guard let data = try? JSONSerialization.data(withJSONObject: body, options: [.sortedKeys, .withoutEscapingSlashes]),
              data.count <= Self.maxNoteBytes else { return nil }
        return String(decoding: data, as: UTF8.self)
    }

    private func basePlaceBody(_ place: PageValue, projects: Set<PageID>) -> [String: Any] {
        var body: [String: Any] = [
            "kind": "tickets",
            "tab": place["tab"].text == "epics" ? "epics" : "tickets",
            "project": place["project"].id.flatMap { projects.contains($0) ? $0.text : nil } ?? "",
            "scrollTop": place["scrollTop"].number.flatMap { (0...1_000_000).contains($0) ? $0 : nil } ?? 0,
        ]
        if let width = place["paneWidth"].number, (240...1_200).contains(width) { body["paneWidth"] = width }
        if let segment = place["segment"].text, Self.validSegments.contains(segment) { body["segment"] = segment }
        return body
    }

    func openTriages(_ place: PageValue, in projects: Set<PageID>) -> [OpenedRecord] {
        place["openTriages"].rows.prefix(64).compactMap { row in
            guard let proj = row["project"].id, let id = row["id"].id,
                  projects.contains(proj), triages[.init(proj, id)] != nil else { return nil }
            return OpenedRecord(project: TicketID(proj.text), id: TicketID(id.text), kind: .triage)
        }
    }

    private func validAnchors(_ rows: [PageValue], projects: Set<PageID>) -> [[String: Any]] {
        rows.prefix(3).compactMap { anchor in
            guard let item = validAnchorItem(anchor["item"].text, projects: projects),
                  let top = anchor["top"].number, (-100_000...100_000).contains(top) else { return nil }
            return ["item": item, "top": top]
        }
    }

    private func validOpenRecord(_ value: PageValue, projects: Set<PageID>) -> [String: String]? {
        guard let kindText = value["kind"].text, let kind = OpenedRecordKind(rawValue: kindText),
              let project = value["project"].id, projects.contains(project),
              let id = value["id"].id, hasOpenedRecord(kind: kind, project: project, id: id) else {
            return nil
        }
        return ["kind": kind.rawValue, "project": project.text, "id": id.text]
    }

    private func hasOpenedRecord(kind: OpenedRecordKind, project: PageID, id: PageID) -> Bool {
        switch kind {
        case .ticket: tickets[.init(project, id)] != nil
        case .triage: triages[.init(project, id)] != nil
        case .epic: epics[.init(project, id)] != nil
        case .batch: batches.contains(.init(project, id))
        case .project: project == id
        }
    }

    private func validAnchorItem(_ text: String?, projects: Set<PageID>) -> String? {
        guard let text else { return nil }
        for prefix in ["ticket:", "triage:", "epic:"] where text.hasPrefix(prefix) {
            let tail = Data(text.utf8.dropFirst(prefix.utf8.count))
            guard let pair = try? JSONDecoder().decode([String].self, from: tail), pair.count == 2 else { continue }
            let project = PageID(pair[0]), id = PageID(pair[1])
            guard projects.contains(project), matchesAnchor(prefix: prefix, project: project, id: id) else { continue }
            guard let encoded = try? JSONSerialization.data(withJSONObject: pair, options: [.withoutEscapingSlashes]) else {
                continue
            }
            let canonical = prefix + String(decoding: encoded, as: UTF8.self)
            return PageID(canonical) == PageID(text) ? canonical : nil
        }
        return nil
    }

    private func matchesAnchor(prefix: String, project: PageID, id: PageID) -> Bool {
        switch prefix {
        case "ticket:": tickets[.init(project, id)] != nil
        case "triage:": triages[.init(project, id)] != nil
        case "epic:": epics[.init(project, id)] != nil
        default: false
        }
    }
}
