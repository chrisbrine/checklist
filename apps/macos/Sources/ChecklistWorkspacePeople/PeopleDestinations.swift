import ChecklistSharedWeb
import Foundation

/// Typed host navigation and sheet callbacks for the shared Agents surface.
/// All targets are re-resolved by the host; the surface never holds a client or signing token.
@MainActor
package protocol PeopleDesk: AnyObject, Sendable {
    func sheets() async -> Set<String>
    func keep(_ projects: Set<PageID>)
    func reread()
    func openProject(_ project: PageID)
    func openTicket(_ ticket: PageID, in project: PageID)
    func openTriage(_ triage: PageID, in project: PageID)
    func openWork(session: PageID, in project: PageID)
    func openSheet(_ sheet: String, project: PageID?, machine: PageID?, session: PageID?)
    func offer(_ title: String, action: @escaping @MainActor () -> Void)
}

/// Typed host navigation callbacks for the shared Activity surface.
@MainActor
package protocol ActivityDesk: AnyObject, Sendable {
    func keep(_ projects: Set<PageID>)
    func reread()
    func openProject(_ project: PageID)
    func openTicket(_ ticket: PageID, in project: PageID)
    func offer(_ title: String, action: @escaping @MainActor () -> Void)
}
