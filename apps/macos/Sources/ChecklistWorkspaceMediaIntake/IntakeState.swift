import ChecklistMedia
import ChecklistOwner
import ChecklistTransport
import Foundation

package enum IntakeDestination: Equatable, Sendable {
    case reviewTypes, newRound(type: String?), newItem(round: String)
    case linkTicket(round: String, item: String? = nil), linkItemTicket(round: String, item: String)
    case intake(round: String), publish(round: String)
}

enum IntakeSection: String {
    case home, type, starter, adopt, round, item, links, source, plan, ready, receipt
}

struct IntakeCursor {
    var previous: [String?] = []
    var current: String?
    var next: String?

    mutating func move(forward: Bool) throws {
        if forward {
            guard let next, current.opaqueID != next.opaqueID else { throw WatchIssue.changed }
            previous.append(current)
            current = next
        } else {
            guard !previous.isEmpty else { throw WatchIssue.changed }
            current = previous.removeLast()
        }
        next = nil
    }
}

struct IntakeState {
    static let pageSize = 20
    var section: IntakeSection = .home
    var projectRevision: Int64 = 0
    var types: [WatchValue] = []
    var type = WatchValue.null
    var rounds: [WatchValue] = []
    var round = WatchValue.null
    var filter = "draft"
    var roundOffset = 0
    var moreRounds = false
    var starter = MediaStarter.generic
    var items: [WatchValue] = []
    var item = WatchValue.null
    var itemPage = IntakeCursor()
    var tickets: [WatchValue] = []
    var ticket = WatchValue.null
    var ticketPage = IntakeCursor()
    var search = ""
    var input = MediaIntakeInput.lines
    var files: [IntakeFile] = []
    var interruptedUpload = false
    var intakeID: String?
    var plan: IntakePlan?
    var row = WatchValue.null
    var slot: String?
    var publication: MediaPublication?
    var offset = 0
    var fields: [String: String] = [:]
    var savedDraft: String?
    var notice = ""

    var draft: Bool { round["state"].string == "draft" }
    var live: Bool { draft || round["state"].string == "open" }
    var enabled: Bool { type["enabled"].bool == true && type["state"].string != "retired" }
    var slots: [WatchValue] { round["type_revision"]["schema"]["slots"].array }
    var declaredFields: [String] { round["type_revision"]["schema"]["fields"].array.compactMap { $0["id"].string } }
    var title: String { (fields["title"] ?? "").trimmingCharacters(in: .whitespacesAndNewlines) }
    var target: WatchValue { item == .null ? round : item }
    var mappingChanged: Bool {
        guard section == .plan, row != .null else { return false }
        let current = (fields["group"] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        let original = row["group_id"].string ?? row["id"].string
        let group = current.isEmpty ? row["id"].string : current
        return group.opaqueID != original.opaqueID || slot.opaqueID != row["slot_id"].string.opaqueID
    }
    var activeIntake: String? {
        round["intakes"].array.last { ["preview", "partial", "capturing"].contains($0["state"].string ?? "") }?["id"].string
    }

    mutating func selectRow(_ selected: WatchValue) {
        row = selected
        slot = row["slot_id"].string
        let group = row["group_id"].string
        fields = ["group": group.opaqueID == row["id"].string.opaqueID ? "" : (group ?? "")]
    }

    mutating func start(_ section: IntakeSection) {
        self.section = section
        starter = .generic
        slot = nil
        savedDraft = nil
        offset = 0
        fields = [:]
        notice = ""
        plan = nil
        row = .null
        publication = nil
        item = .null
        itemPage = .init()
        ticket = .null
        ticketPage = .init()
        files = []
        input = .lines
        search = ""
        items = []
        tickets = []
    }

    mutating func definition(_ value: WatchValue) throws {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        fields["definition"] = String(decoding: try encoder.encode(value), as: UTF8.self)
    }

    var editorKeys: [String?] {
        [section.rawValue, type["id"].string, type["revision"].display, round["id"].string,
         round["revision"].display, input.rawValue, plan?.id, plan?.record["revision"].display,
         section == .plan ? nil : row["id"].string, starter.wireID]
    }

    func editor(project: String) throws -> DraftScope {
        DraftScope(projectID: project, form: "media-editor:" + (try JSONEncoder().encode(editorKeys)).ownerDigest)
    }
}

extension Array where Element == WatchValue {
    func exact(_ id: String) throws -> WatchValue {
        guard let value = first(where: { $0["id"].string.opaqueID == id.opaqueID }) else { throw WatchIssue.changed }
        return value
    }

    func checked(project: String? = nil) throws -> Self {
        let ids = try map { try $0.requiredText("id").opaqueID }
        guard ids.count == Set(ids).count else { throw WatchIssue.changed }
        if let project, !allSatisfy({ $0["project_id"].string.opaqueID == project.opaqueID }) { throw WatchIssue.changed }
        return self
    }
}
