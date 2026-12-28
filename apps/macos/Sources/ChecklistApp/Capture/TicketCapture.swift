import ChecklistOwner
import ChecklistTransport
import Foundation

package struct TicketCapture: Codable, Equatable, Sendable {
    package static let storage = DraftScope(projectID: nil, form: "ticket-capture")
    package var identity = UUID()
    package var project = ""
    package var epic = ""
    package var title = ""
    package var brief = ""
    package var pending = false
    package var kind: CaptureKind?
    package var starterFields: [String: String]?
    var epicDraft: CaptureEpicDraft?
    var previousEpics: [OpaqueID: String]?
    package var files: [StagedTicketAttachment]?
    var references: [CaptureReference]?
    var settledReference: CaptureReferenceCompletion?
    var attachmentCount: Int { (files?.count ?? 0) + (references?.count ?? 0) }
    var processedInputs: Set<UUID>?
    var created: CaptureCompletion?
    var settledFile: CaptureFileCompletion?
    var settledEpic: CaptureEpicCompletion?

    package var target: DraftScope { .init(projectID: project, form: "capture:" + identity.uuidString) }
    package var ready: Bool {
        !project.isEmpty && !epic.isEmpty && !title.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    static func storage(for draftID: String?) -> DraftScope {
        guard let draftID else { return storage }
        return .init(projectID: nil, form: "ticket-capture:" + Data(draftID.utf8).ownerDigest)
    }

    package static func restore(using client: ChecklistClient, draftID: String? = nil) async throws -> Self? {
        guard let data = try await client.draft(for: storage(for: draftID)) else { return nil }
        return try JSONDecoder().decode(Self.self, from: data)
    }

    package func save(using client: ChecklistClient, draftID: String? = nil) async throws {
        try await client.saveDraft(JSONEncoder().encode(self), target: Self.storage(for: draftID))
    }

    package func submit(using client: ChecklistClient) async throws -> OwnerResult {
        guard ready, pending, created == nil else { throw ClientError.invalidRequest }
        let scope = try await client.currentScope()
        let action = try OwnerAction("task_create", project: project, subject: identity.uuidString,
                                     fields: commandFields()) { [self] in
            let result = try await client.ownerRead(["v1", "projects", project, "epics"], project: project,
                                                    arguments: [.init(name: "epic_id", value: epic)])
            guard result["groups"].array.contains(where: matchesEpic) else { throw ClientError.stale }
            if let references, !references.isEmpty {
                let workspace = try await CaptureWorkspace.read(project, using: client)
                for reference in references { try reference.checkSelection(in: workspace) }
            }
            if let kind {
                let current = try await CaptureDirectory.project(project, using: client)
                guard CaptureDefaults(current["capture_defaults"]).kinds.contains(kind) else { throw ClientError.stale }
            }
        }
        return try await action.captureSubmit(using: client, scope: scope, target: target)
    }

    package func commandFields() throws -> [String: WatchValue] {
        guard title.utf8.count <= 2_000 else { throw CaptureInputError.longField("Title", 2_000) }
        guard brief.utf8.count <= 65_536 else { throw CaptureInputError.longField("Brief", 65_536) }
        var fields: [String: WatchValue] = ["title": .string(title), "brief": .string(brief), "epic_id": .string(epic)]
        if let kind {
            fields["kind"] = .string(kind.rawValue)
            let values = try kind.parameters(starterFields ?? [:])
            if !values.isEmpty { fields["starter_fields"] = .object(values.mapValues(WatchValue.string)) }
        }
        return fields
    }

    func matchesEpic(_ entry: WatchValue) -> Bool {
        entry["id"].string.opaqueID == epic.opaqueID && CaptureEpic(entry, project: project) != nil
    }

    package func createdTicket(_ data: WatchValue) throws -> WatchID {
        guard data["project_id"].string.opaqueID == project.opaqueID,
              data["epic_id"].string.opaqueID == epic.opaqueID,
              let id = data["id"].string, !id.isEmpty else { throw ClientError.invalidResponse }
        return WatchID(project, id)
    }

    mutating func changeProject(_ id: String) {
        guard id.opaqueID != project.opaqueID else { return }
        if !project.isEmpty, !epic.isEmpty { previousEpics = (previousEpics ?? [:]).merging([project.opaqueID: epic]) { _, latest in latest } }
        project = id
        epic = previousEpics?[id.opaqueID] ?? ""
        kind = nil
        starterFields = nil
        epicDraft = nil
    }

    func followingDraft() -> Self {
        TicketCapture(project: project, epic: epic, previousEpics: previousEpics, processedInputs: processedInputs,
                      settledEpic: settledEpic)
    }
}

extension TicketCapture {
    package init(project: String = "", epic: String = "", title: String = "", brief: String = "",
                 kind: CaptureKind? = nil) {
        self.project = project
        self.epic = epic
        self.title = title
        self.brief = brief
        self.kind = kind
    }
}

struct CaptureCompletion: Codable, Equatable, Sendable {
    let id: String
    let command: String
    var revision: Int64?
}

struct CaptureFileCompletion: Codable, Equatable, Sendable {
    let file: StagedTicketAttachment
    let command: String
}

struct CaptureEpicCompletion: Codable, Equatable, Sendable {
    let target: DraftScope
    let command: String
}
