import Foundation

/// A displayed record with the exact revision the host delivered to the view.
package struct DisplayedRevision: Equatable, Sendable {
    package let project: TicketID
    package let id: TicketID
    package let revision: TicketID

    package init(project: TicketID, id: TicketID, revision: TicketID) {
        self.project = project
        self.id = id
        self.revision = revision
    }
}

package struct TicketSelectionIntent: Equatable, Sendable {
    package let project: TicketID
    package let target: TicketSelectionTarget
    package let revision: TicketID

    package init(project: TicketID, target: TicketSelectionTarget, revision: TicketID) {
        self.project = project
        self.target = target
        self.revision = revision
    }
}

package struct TicketChangeIntent: Equatable, Sendable {
    package let target: DisplayedRevision
    package let what: TicketChangeField
    package let anchor: TicketAnchor

    package init(target: DisplayedRevision, what: TicketChangeField, anchor: TicketAnchor) {
        self.target = target
        self.what = what
        self.anchor = anchor
    }
}

package struct TicketFormIntent: Equatable, Sendable {
    package let target: DisplayedRevision
    package let form: TicketEditForm

    package init(target: DisplayedRevision, form: TicketEditForm) {
        self.target = target
        self.form = form
    }
}

/// Manages a displayed file or earlier file link (`target.id` is the attachment ID, `target.revision` its link revision).
package struct FileManageIntent: Equatable, Sendable {
    package let target: DisplayedRevision
    package let task: TicketID
    package let handle: TicketHandle
    package let isEarlierFile: Bool

    package init(target: DisplayedRevision, task: TicketID, handle: TicketHandle, isEarlierFile: Bool) {
        self.target = target
        self.task = task
        self.handle = handle
        self.isEarlierFile = isEarlierFile
    }
}

package struct DisplayedFileTarget: Equatable, Sendable {
    package let project: TicketID
    package let task: TicketID
    package let attachment: TicketID
    package let version: TicketID
    package let digest: TicketID

    package init(project: TicketID, task: TicketID, attachment: TicketID, version: TicketID, digest: TicketID) {
        self.project = project
        self.task = task
        self.attachment = attachment
        self.version = version
        self.digest = digest
    }
}

package enum HandOutTarget: Equatable, Sendable {
    case file(DisplayedFileTarget)
    case link(project: TicketID, record: TicketID, link: VerifiedLink)
}

package struct HandOutIntent: Equatable, Sendable {
    package let handle: TicketHandle
    package let target: HandOutTarget

    package init(handle: TicketHandle, target: HandOutTarget) {
        self.handle = handle
        self.target = target
    }
}

package struct RowMenuIntent: Equatable, Sendable {
    package let project: TicketID
    package let task: TicketID
    package let key: TicketID
    package let anchor: TicketAnchor

    package init(project: TicketID, task: TicketID, key: TicketID, anchor: TicketAnchor) {
        self.project = project
        self.task = task
        self.key = key
        self.anchor = anchor
    }
}

package struct CopyTextIntent: Equatable, Sendable {
    package let project: TicketID
    package let target: CopyTextTarget
    package let part: CopyTextPart

    package init(project: TicketID, target: CopyTextTarget, part: CopyTextPart) {
        self.project = project
        self.target = target
        self.part = part
    }
}

package struct GroupFormIntent: Equatable, Sendable {
    package let project: TicketID
    package let group: TicketGroupKind
    package let groupID: TicketID?
    package let revision: TicketID?
    package let form: GroupEditForm

    package init(
        project: TicketID,
        group: TicketGroupKind,
        groupID: TicketID?,
        revision: TicketID?,
        form: GroupEditForm
    ) {
        self.project = project
        self.group = group
        self.groupID = groupID
        self.revision = revision
        self.form = form
    }
}

package struct BulkFormIntent: Equatable, Sendable {
    package let project: TicketID
    package let change: BulkChangeKind
    package let targets: [DisplayedRevision]

    package init(project: TicketID, change: BulkChangeKind, targets: [DisplayedRevision]) {
        self.project = project
        self.change = change
        self.targets = targets
    }
}

package struct WorkFormIntent: Equatable, Sendable {
    package let target: DisplayedRevision
    package let form: WorkEditForm

    package init(target: DisplayedRevision, form: WorkEditForm) {
        self.target = target
        self.form = form
    }
}

package struct ReviewFormIntent: Equatable, Sendable {
    package let project: TicketID
    package let task: TicketID
    package let form: ReviewEditForm
    package let targetID: TicketID?

    package init(project: TicketID, task: TicketID, form: ReviewEditForm, targetID: TicketID?) {
        self.project = project
        self.task = task
        self.form = form
        self.targetID = targetID
    }
}

package struct HandoffFormIntent: Equatable, Sendable {
    package let project: TicketID
    package let task: TicketID
    package let form: HandoffEditForm

    package init(project: TicketID, task: TicketID, form: HandoffEditForm) {
        self.project = project
        self.task = task
        self.form = form
    }
}

package struct SavedViewIntent: Equatable, Sendable {
    package let action: SavedViewAction
    package let project: TicketID?
    package let id: TicketID?
    package let name: String?

    package init(action: SavedViewAction, project: TicketID?, id: TicketID?, name: String?) {
        self.action = action
        self.project = project
        self.id = id
        self.name = name
    }
}

package struct SavedViewSummary: Equatable, Sendable {
    package let id: TicketID
    package let name: String
    package let isActive: Bool

    package init(id: TicketID, name: String, isActive: Bool) {
        self.id = id
        self.name = name
        self.isActive = isActive
    }
}

package struct OpenedRecord: Equatable, Sendable {
    package let project: TicketID
    package let id: TicketID
    package let kind: OpenedRecordKind

    package init(project: TicketID, id: TicketID, kind: OpenedRecordKind) {
        self.project = project
        self.id = id
        self.kind = kind
    }
}

package struct TicketQuery: Equatable, Sendable {
    package var project: TicketID?
    package var search: String
    package var status: TicketID
    package var tag: TicketID
    package var tagIDs: [TicketID]
    package var tagMode: TicketTagMatchMode
    package var grouping: TicketGroupingMode
    package var order: TicketOrderMode
    package var epic: TicketID?
    package var triage: TicketID?
    package var plannedAssignee: TicketID?
    package var actualAssignee: TicketID?
    package var sourceProvider: TicketID?
    package var externalState: TicketID?
    package var surface: TicketSurfaceMode

    package init(project: TicketID? = nil, search: String = "", surface: TicketSurfaceMode = .current) {
        self.project = project
        self.search = search
        self.status = TicketID("all")
        self.tag = TicketID("all")
        self.tagIDs = []
        self.tagMode = .any
        self.grouping = .status
        self.order = .manual
        self.epic = nil
        self.triage = nil
        self.plannedAssignee = nil
        self.actualAssignee = nil
        self.surface = surface
    }
}
