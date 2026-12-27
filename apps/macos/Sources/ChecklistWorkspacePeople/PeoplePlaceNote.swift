import ChecklistSharedWeb
import Foundation

extension DisplayedPeople {
    private static let anchorRange: ClosedRange<Int64> = -100_000...100_000

    /// Rebuilds the Agents place note strictly from known, in-scope IDs and booleans.
    /// Never persists search text, message contents, drafts, or arbitrary fields.
    func keptNote(of place: PageValue, in projects: Set<PageID>) -> String? {
        guard !place.names.isEmpty else { return nil }
        let selectedProject = place["project"].id.flatMap { projects.contains($0) ? $0.text : nil } ?? ""
        let session = validatedSession(place["session"], in: projects)
        let anchors = place["anchors"].rows.prefix(3).compactMap { validatedAnchor($0, in: projects) }
        return PeopleReads.canonicalJSON([
            "project": selectedProject,
            "isQuiet": place["isQuiet"].flag == true,
            "session": session.map { ["project": $0.project.text, "id": $0.id.text] as Any } ?? NSNull(),
            "anchors": anchors,
        ] as [String: Any])
    }

    private func validatedSession(_ value: PageValue, in projects: Set<PageID>) -> ScopedKey? {
        guard let project = value["project"].id,
              projects.contains(project),
              let id = value["id"].id,
              hasSession(id, in: project)
        else { return nil }
        return ScopedKey(project: project, id: id)
    }

    private func validatedAnchor(_ anchor: PageValue, in projects: Set<PageID>) -> [String: Any]? {
        guard let item = anchor["item"].text,
              let top = anchor["top"].number,
              Self.anchorRange.contains(top),
              let canonical = canonicalRowKey(item, in: projects)
        else { return nil }
        return ["item": canonical, "top": top]
    }

    private func canonicalRowKey(_ text: String, in projects: Set<PageID>) -> String? {
        for kind in ["machine:", "session:"] where text.hasPrefix(kind) {
            let suffix = Data(text.utf8.dropFirst(kind.utf8.count))
            guard let parts = try? JSONDecoder().decode([String].self, from: suffix), parts.count == 2 else {
                return nil
            }
            let project = PageID(parts[0]), id = PageID(parts[1])
            guard projects.contains(project) else { return nil }
            let exists = kind == "machine:" ? hasComputer(id, in: project) : hasSession(id, in: project)
            guard exists, let encoded = PeopleReads.canonicalJSON(parts) else { return nil }
            let rebuilt = kind + encoded
            return PageID(rebuilt) == PageID(text) ? rebuilt : nil
        }
        return nil
    }
}

enum ActivityPlaceNote {
    /// Rebuilds the Activity place note strictly from an authorized project ID and display toggle.
    /// Never persists search text, typed input, cursors, or event reasons.
    static func kept(of place: PageValue, in projects: Set<PageID>) -> String? {
        guard !place.names.isEmpty else { return nil }
        let selectedProject = place["project"].id.flatMap { projects.contains($0) ? $0.text : nil } ?? ""
        return PeopleReads.canonicalJSON([
            "project": selectedProject,
            "isExact": place["isExact"].flag == true,
        ] as [String: Any])
    }
}
