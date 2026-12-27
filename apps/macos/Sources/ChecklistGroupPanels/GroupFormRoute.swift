import ChecklistGroups
import ChecklistListOptions
import ChecklistTicketIntents
import ChecklistTransport
import Foundation

/// Validated route for one Epic or Triage sheet opened from the shared page.
package struct GroupFormRoute: Equatable, Sendable {
    package enum Action: Equatable, Sendable {
        case create
        case edit
        case archive
        case members
        case moveIn
        case moveOut
        case status
        case orchestrate
        case finish
    }

    package let project: String
    package let kind: ChecklistGroupKind
    package let groupID: String?
    package let expectedRevision: Int64?
    package let action: Action

    package init(
        project: String,
        kind: ChecklistGroupKind,
        groupID: String?,
        expectedRevision: Int64?,
        action: Action
    ) {
        self.project = project
        self.kind = kind
        self.groupID = groupID
        self.expectedRevision = expectedRevision
        self.action = action
    }

    package var title: String {
        switch action {
        case .create: "New \(kind.title)"
        case .edit: "Edit \(kind.title)"
        case .archive: "Archive or restore \(kind.title)"
        case .members: "Manage Triage members"
        case .moveIn: "Move tickets into Epic"
        case .moveOut: "Move tickets out of Epic"
        case .status: "Apply status to all members"
        case .orchestrate: "Triage orchestration"
        case .finish: "Finish orchestration"
        }
    }

    /// Validates group/form pairing and exact displayed revision before any native sheet mounts.
    package static func resolve(_ intent: GroupFormIntent) -> Self? {
        let project = intent.project.rawValue
        guard !project.isEmpty else { return nil }
        let kind: ChecklistGroupKind = intent.group == .epic ? .epic : .triage
        guard let action = resolveAction(kind: kind, form: intent.form) else { return nil }
        if action == .create {
            guard intent.groupID == nil else { return nil }
            return Self(project: project, kind: kind, groupID: nil, expectedRevision: nil, action: .create)
        }
        guard let id = intent.groupID?.rawValue, !id.isEmpty,
              let revText = intent.revision?.rawValue,
              let rev = parsePositiveRevision(revText) else { return nil }
        return Self(project: project, kind: kind, groupID: id, expectedRevision: rev, action: action)
    }

    private static func resolveAction(kind: ChecklistGroupKind, form: GroupEditForm) -> Action? {
        switch (kind, form) {
        case (_, .new): .create
        case (_, .edit): .edit
        case (_, .archive): .archive
        case (.triage, .members): .members
        case (.epic, .moveIn): .moveIn
        case (.epic, .moveOut): .moveOut
        case (.triage, .status): .status
        case (.triage, .orchestrate): .orchestrate
        case (.triage, .finish): .finish
        default: nil
        }
    }

    package static func parsePositiveRevision(_ raw: String) -> Int64? {
        guard let value = Int64(raw), value > 0, String(value) == raw else { return nil }
        return value
    }
}

/// Validated route for one bulk change, undo, or recovery sheet opened from the shared page.
package struct BulkFormRoute: Equatable, Sendable {
    package static let maxTargets = 200

    package struct CheckedTarget: Equatable, Sendable {
        package let id: String
        package let revision: Int64

        package init(id: String, revision: Int64) {
            self.id = id
            self.revision = revision
        }
    }

    package enum Kind: Equatable, Sendable {
        case edit(TicketBulkKind, [CheckedTarget])
        case undo
        case recover
    }

    package let project: String
    package let kind: Kind

    package init(project: String, kind: Kind) {
        self.project = project
        self.kind = kind
    }

    package var title: String {
        switch kind {
        case .edit: "Change tickets"
        case .undo: "Undo ticket changes"
        case .recover: "Recover bulk changes"
        }
    }

    /// Validates project scope, 1...200 unique targets, and positive displayed revisions.
    package static func resolve(_ intent: BulkFormIntent) -> Self? {
        let project = intent.project.rawValue
        guard !project.isEmpty else { return nil }
        switch intent.change {
        case .undo:
            guard intent.targets.isEmpty else { return nil }
            return Self(project: project, kind: .undo)
        case .recover:
            guard intent.targets.isEmpty else { return nil }
            return Self(project: project, kind: .recover)
        default:
            guard let bulkKind = mapBulkKind(intent.change),
                  let targets = checkedTargets(intent.targets, project: project) else { return nil }
            return Self(project: project, kind: .edit(bulkKind, targets))
        }
    }

    package static func mapBulkKind(_ change: BulkChangeKind) -> TicketBulkKind? {
        switch change {
        case .status: .status
        case .tags: .tags
        case .assignee: .assignee
        case .epic: .epic
        case .triage: .triage
        case .archive: .archive
        case .undo, .recover: nil
        }
    }

    private static func checkedTargets(_ raw: [DisplayedRevision], project: String) -> [CheckedTarget]? {
        guard (1...maxTargets).contains(raw.count) else { return nil }
        var seen = Set<OpaqueID>()
        var checked: [CheckedTarget] = []
        checked.reserveCapacity(raw.count)
        for item in raw {
            let taskID = item.id.rawValue
            guard item.project.rawValue.opaqueID == project.opaqueID,
                  !taskID.isEmpty,
                  seen.insert(taskID.opaqueID).inserted,
                  let rev = GroupFormRoute.parsePositiveRevision(item.revision.rawValue) else { return nil }
            checked.append(CheckedTarget(id: taskID, revision: rev))
        }
        return checked
    }
}
