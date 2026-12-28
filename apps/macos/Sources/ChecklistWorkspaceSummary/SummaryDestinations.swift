import ChecklistSharedWeb
import Foundation

struct SummaryScopedKey: Hashable {
    let project: PageID
    let id: PageID
}

struct SummaryRequestKey: Hashable {
    let project: PageID
    let kind: String
    let id: PageID
}

/// A window owns current grants, navigation and the native installation/account identity.
@MainActor
package protocol SummaryDesk: AnyObject, Sendable {
    func keep(_ projects: Set<PageID>)
    func reread()
    func validateProject(_ project: PageID) async -> Bool
    func openProject(_ project: PageID)
    func offer(_ title: String, action: @escaping @MainActor () -> Void)
}

package protocol OverviewDesk: SummaryDesk {
    func offerClear(_ action: @escaping @MainActor (Bool) -> Void)
    func digestKey(project: PageID?) async throws -> String
    func validateTicket(_ ticket: PageID, in project: PageID) async -> Bool
    func validateRequest(project: PageID, kind: String, id: PageID) async -> Bool
    func openTicket(_ ticket: PageID, in project: PageID)
    func openInbox(project: PageID?, kind: String?, id: PageID?, query: String?)
}

package protocol ProjectInfoDesk: SummaryDesk {
    func validateSettings(project: PageID) async -> Bool
    func openSettings(project: PageID)
}

// Unwired windows have no authority. These are requirements so overrides dispatch through the protocols.
package extension SummaryDesk {
    func validateProject(_ project: PageID) async -> Bool { false }
}

package extension OverviewDesk {
    func offerClear(_ action: @escaping @MainActor (Bool) -> Void) { action(false) }
    func digestKey(project: PageID?) async throws -> String { throw PageRefusal() }
    func validateTicket(_ ticket: PageID, in project: PageID) async -> Bool { false }
    func validateRequest(project: PageID, kind: String, id: PageID) async -> Bool { false }
    func openInbox(project: PageID?, kind: String?, id: PageID?, query: String?) {}
}

package extension ProjectInfoDesk {
    func validateSettings(project: PageID) async -> Bool { false }
}
