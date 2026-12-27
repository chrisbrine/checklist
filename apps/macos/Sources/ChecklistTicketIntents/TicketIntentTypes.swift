import Foundation

private struct ExactUTF8: Hashable, Sendable {
    let value: String

    static func == (lhs: Self, rhs: Self) -> Bool {
        lhs.value.utf8.elementsEqual(rhs.value.utf8)
    }

    func hash(into hasher: inout Hasher) {
        for byte in value.utf8 { hasher.combine(byte) }
    }
}

/// Byte-exact identifier carried across the page border. Two texts that look alike
/// in Unicode normalization still identify distinct records.
package struct TicketID: Hashable, Sendable {
    private let storage: ExactUTF8
    package var rawValue: String { storage.value }
    package init(_ rawValue: String) { storage = ExactUTF8(value: rawValue) }
}

/// Random 128-bit per-view handle issued by the host for a displayed file, earlier file, or link.
package struct TicketHandle: Hashable, Sendable {
    private let storage: ExactUTF8
    package var rawValue: String { storage.value }
    package init(_ rawValue: String) { storage = ExactUTF8(value: rawValue) }
}

/// How a ticket form or sheet was opened.
package enum FormEntry: String, Equatable, Sendable {
    case native
    case page
}

/// A host-verified HTTPS URL extracted from a delivered reply (no userinfo, control, or bidi characters).
package struct VerifiedLink: Equatable, Sendable {
    package let url: URL

    package init?(_ url: URL) {
        let text = url.absoluteString
        guard text.utf8.count <= 2_048,
              let components = URLComponents(url: url, resolvingAgainstBaseURL: false),
              components.scheme?.lowercased() == "https",
              let host = components.host, !host.isEmpty,
              components.user == nil, components.password == nil,
              !Self.hasUnsafeScalar(text),
              text.removingPercentEncoding.map(Self.hasUnsafeScalar) != true,
              !Self.hasUserinfoMarker(text) else {
            return nil
        }
        self.url = url
    }

    private static func hasUnsafeScalar(_ text: String) -> Bool {
        text.unicodeScalars.contains { scalar in
            if scalar.properties.generalCategory == .control { return true }
            let value = scalar.value
            return (0x202A...0x202E).contains(value)
                || (0x2066...0x2069).contains(value)
                || value == 0x200E || value == 0x200F || value == 0x061C
        }
    }

    private static func hasUserinfoMarker(_ text: String) -> Bool {
        guard let schemeEnd = text.range(of: "://")?.upperBound else { return true }
        let rest = text[schemeEnd...]
        let authorityEnd = rest.firstIndex { $0 == "/" || $0 == "?" || $0 == "#" } ?? rest.endIndex
        return rest[..<authorityEnd].contains("@")
    }
}

/// Requested anchor rectangle inside the page area. The host treats this as a hint and clamps panels inside the page.
package struct TicketAnchor: Equatable, Sendable {
    package let x: Int
    package let y: Int
    package let width: Int
    package let height: Int

    package init(x: Int, y: Int, width: Int, height: Int) {
        self.x = x
        self.y = y
        self.width = max(0, width)
        self.height = max(0, height)
    }
}

/// Which displayed record is selected for the bottom strip or a note.
package enum TicketSelectionTarget: Equatable, Sendable {
    case ticket(TicketID)
    case triage(TicketID)
}

/// Which displayed record is targeted by a copy-text panel.
package enum CopyTextTarget: Equatable, Sendable {
    case ticket(TicketID)
    case message(TicketID)
}

/// Closed set of form families routed to the four native panel providers.
package enum TicketFormKind: String, CaseIterable, Hashable, Sendable {
    case ticketChange = "ticket_change"
    case ticketForm = "ticket_form"
    case newTicket = "new_ticket"
    case note
    case noteCorrect = "note_correct"
    case filesAdd = "files_add"
    case fileManage = "file_manage"
    case fileLookup = "file_lookup"
    case sourceLookup = "source_lookup"
    case handOut = "hand_out"
    case copyText = "copy_text"
    case groupForm = "group_form"
    case bulkForm = "bulk_form"
    case workForm = "work_form"
    case reviewForm = "review_form"
    case handoffForm = "handoff_form"
}

package enum TicketChangeField: String, CaseIterable, Equatable, Sendable {
    case status
    case priority
    case tags
    case assignee
    case epic
}

package enum TicketEditForm: String, CaseIterable, Equatable, Sendable {
    case title
    case brief
    case acceptance
    case links
    case archive
}

package enum TicketGroupKind: String, CaseIterable, Equatable, Sendable {
    case epic
    case triage
}

package enum GroupEditForm: String, CaseIterable, Equatable, Sendable {
    case new
    case edit
    case archive
    case members
    case moveIn = "move_in"
    case moveOut = "move_out"
    case status
    case orchestrate
    case finish
}

package enum BulkChangeKind: String, CaseIterable, Equatable, Sendable {
    case status
    case tags
    case assignee
    case epic
    case triage
    case archive
    case undo
    case recover
}

package enum WorkEditForm: String, CaseIterable, Equatable, Sendable {
    case start
    case checkpoint
    case submit
    case decision
    case release
    case acknowledge
    case recoverClaim = "recover_claim"
    case checkStopped = "check_stopped"
    case complete
}

package enum ReviewEditForm: String, CaseIterable, Equatable, Sendable {
    case prepare
    case retry
    case inspect
    case waive
    case release
}

package enum HandoffEditForm: String, CaseIterable, Equatable, Sendable {
    case codex
    case manual
    case access
}

package enum NativeTicketSheet: String, CaseIterable, Equatable, Sendable {
    case projectSettings = "project_settings"
    case requirements
}

package enum CopyTextPart: String, CaseIterable, Equatable, Sendable {
    case source
    case id
}

package enum SavedViewAction: String, CaseIterable, Equatable, Sendable {
    case list
    case apply
    case save
    case update
    case remove
    case defaults
}

package enum OpenedRecordKind: String, CaseIterable, Equatable, Sendable {
    case ticket
    case triage
    case batch
    case epic
    case project
}

package enum TicketSurfaceMode: String, CaseIterable, Equatable, Sendable {
    case current
    case closed
    case done
    case canceled
    case archived
    case trash
}

package enum TicketTagMatchMode: String, CaseIterable, Equatable, Sendable {
    case any
    case all
    case none
}

package enum TicketGroupingMode: String, CaseIterable, Equatable, Sendable {
    case status
    case epic
    case none
}

package enum TicketOrderMode: String, CaseIterable, Equatable, Sendable {
    case manual
    case priority
    case updated = "updated_desc"
}
