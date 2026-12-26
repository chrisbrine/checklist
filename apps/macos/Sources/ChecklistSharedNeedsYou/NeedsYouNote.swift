import ChecklistSharedWeb
import Foundation

extension NeedsYouShown {
    /// The place for the page that follows after a dropped connection: which list, which request and which rows stood on the
    /// screen. It is built anew from words of this list and IDs that a reply named. Whatever else the page sent is left out,
    /// so neither a search nor an answer can stand in it.
    func note(of place: PageValue, in projects: Set<PageID>) -> String? {
        guard !place.names.isEmpty else { return nil }
        func word(_ name: String, _ words: [String]) -> String { words.first { $0 == place[name].text } ?? words[0] }
        let request = record(place["request"]["project"].id, place["request"]["id"].id).flatMap { requests.contains($0) ? $0 : nil }
        let anchors = place["anchors"].rows.prefix(3).compactMap { anchor -> [String: Any]? in
            guard let row = row(anchor["item"].text), let top = anchor["top"].number, (-100_000...100_000).contains(top) else { return nil }
            return ["item": row, "top": top]
        }
        return NeedsYouCall.text([
            "segment": word("segment", ["requests", "tickets"]), "status": word("status", ["open", "snoozed", "answered", "all"]),
            "project": place["project"].id.flatMap { projects.contains($0) ? $0.text : nil } ?? "",
            "request": request.map { ["project": $0.project.text, "id": $0.id.text] as Any } ?? NSNull(),
            "isOpen": request != nil && place["isOpen"].flag == true, "anchors": anchors,
        ] as [String: Any])
    }

    private func record(_ project: PageID?, _ id: PageID?) -> NeedsYouRequest? { project.flatMap { project in id.map { NeedsYouRequest(project: project, id: $0) } } }

    /// The name of a row, `request:["p","r"]` or `ticket:["p","t"]`, when a reply named that record and nothing else stands in it.
    private func row(_ text: String?) -> String? {
        for (kind, known) in [("request:", requests), ("ticket:", tickets)] {
            guard let text, text.hasPrefix(kind), let parts = try? JSONDecoder().decode([String].self, from: Data(text.utf8.dropFirst(kind.utf8.count))),
                  parts.count == 2, known.contains(.init(project: PageID(parts[0]), id: PageID(parts[1]))) else { continue }
            let name = kind + NeedsYouCall.text(parts)
            return PageID(name) == PageID(text) ? name : nil
        }
        return nil
    }
}
