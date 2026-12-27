import ChecklistOwner
import ChecklistTransport
import Foundation

struct CaptureEpic: Identifiable, Sendable {
    let id: String
    let title: String

    init?(_ row: WatchValue, project: String) {
        guard let id = row["id"].string, !id.isEmpty, row["archived"].bool == false,
              (row["project_id"].string ?? project).opaqueID == project.opaqueID else { return nil }
        self.id = id
        title = row.text("name", "key") ?? id
    }
}

struct CaptureEpicPage: Sendable {
    let epics: [CaptureEpic]
    let cursor: String?
    let reset: Bool
}

enum CaptureDirectory {
    static func epics(using client: ChecklistClient, project: String, cursor: String?) async throws -> CaptureEpicPage {
        do {
            return try await epicPage(using: client, project: project, cursor: cursor, reset: false)
        } catch ClientError.refused(_, "CURSOR_RESET") where cursor != nil {
            return try await epicPage(using: client, project: project, cursor: nil, reset: true)
        }
    }

    private static func epicPage(using client: ChecklistClient, project: String, cursor: String?, reset: Bool)
        async throws -> CaptureEpicPage {
        var arguments = [URLQueryItem(name: "limit", value: "40")]
        if let cursor { arguments.append(.init(name: "cursor", value: cursor)) }
        let result = try await client.ownerRead(["v1", "projects", project, "epics"], project: project, arguments: arguments)
        let epics = try result.requireArray("groups").compactMap { CaptureEpic($0, project: project) }
        return .init(epics: epics, cursor: result["next_cursor"].string, reset: reset)
    }

    static func project(_ id: String, using client: ChecklistClient) async throws -> WatchValue {
        let result = try await client.ownerRead(["v1", "projects"])
        guard let row = try result.requireArray("projects").first(where: {
            $0["id"].string.opaqueID == id.opaqueID && $0["archived"].bool != true
        }) else { throw ClientError.revoked }
        return row
    }

    static func defaults(for project: CaptureProject, using client: ChecklistClient) async throws -> CaptureDefaults {
        let value = try await client.ownerRead(["v1", "projects", project.id, "settings"], project: project.id)
        guard value["id"].string.opaqueID == project.id.opaqueID else { throw ClientError.stale }
        if case .object = value["capture_defaults"] { return CaptureDefaults(value["capture_defaults"]) }
        return project.defaults
    }
}

package struct CaptureEpicDraft: Codable, Equatable, Sendable {
    package var id = UUID()
    package var name = ""
    package var pending = false

    package init(id: UUID = UUID(), name: String = "", pending: Bool = false) {
        self.id = id
        self.name = name
        self.pending = pending
    }

    package func target(project: String) -> DraftScope {
        .init(projectID: project, form: "capture-epic:" + id.uuidString)
    }

    package func submit(using client: ChecklistClient, project: String) async throws -> OwnerResult {
        let title = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !title.isEmpty else { throw ClientError.invalidRequest }
        guard title.utf8.count <= 200 else { throw CaptureInputError.longField("Epic name", 200) }
        let scope = try await client.currentScope()
        let action = try OwnerAction("epic_create", project: project, subject: id.uuidString, fields: [
            "name": .string(title),
        ]) {
            _ = try await CaptureDirectory.project(project, using: client)
        }
        return try await action.captureSubmit(using: client, scope: scope, target: target(project: project))
    }
}

extension OwnerAction {
    func captureSubmit(using client: ChecklistClient, scope: InstallationScope, target: DraftScope) async throws -> OwnerResult {
        if let command = try await client.featureCommand(for: target) {
            return try await retry(command.id, using: client, scope: scope, feature: target)
        }
        return try await send(using: client, scope: scope, feature: .init(scope: target))
    }
}
