import ChecklistSharedWeb
import ChecklistTicketIntents
import Foundation

extension DisplayedTickets {
    private static let maxNoteBytes = 8_000

    /// Rebuilds the tickets place note strictly from known IDs and closed enums.
    /// Never retains search text or arbitrary page strings.
    package func keptNote(of place: PageValue, in projects: Set<PageID>) -> String? {
        guard !place.names.isEmpty else { return nil }
        let project = place["project"].id.flatMap { projects.contains($0) ? $0.text : nil } ?? ""
        let paneWidth = place["paneWidth"].number.flatMap { (240...1_200).contains($0) ? $0 : nil }
        let tab = place["tab"].text.flatMap { ["tickets", "epics"].contains($0) ? $0 : nil } ?? "tickets"
        var body: [String: Any] = [
            "form": "tickets",
            "tab": tab,
            "project": project,
            "openTriages": validOpenTriages(place["openTriages"].rows, projects: projects),
            "anchors": validAnchors(place["anchors"].rows, projects: projects),
        ]
        if let paneWidth { body["paneWidth"] = paneWidth }
        if let open = validOpenRecord(place["open"], projects: projects) { body["open"] = open }
        guard let data = try? JSONSerialization.data(withJSONObject: body, options: [.sortedKeys, .withoutEscapingSlashes]),
              data.count <= Self.maxNoteBytes else { return nil }
        return String(decoding: data, as: UTF8.self)
    }

    private func validOpenTriages(_ rows: [PageValue], projects: Set<PageID>) -> [[String: String]] {
        rows.prefix(64).compactMap { row in
            guard let proj = row["project"].id, let id = row["id"].id,
                  projects.contains(proj), triages[.init(proj, id)] != nil else { return nil }
            return ["project": proj.text, "id": id.text]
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
