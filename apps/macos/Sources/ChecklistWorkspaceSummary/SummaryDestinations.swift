import ChecklistSharedWeb
import Foundation

/// Typed host navigation and local digest callbacks for the shared Overview surface.
/// Never accepts a timestamp from JavaScript; the host computes any new digest cutoff locally.
@MainActor
package protocol OverviewDesk: AnyObject, Sendable {
    func keep(_ projects: Set<PageID>)
    func reread()
    func openProject(_ project: PageID)
    func openTicket(_ ticket: PageID, in project: PageID)
    func openInbox(project: PageID?, kind: String?, id: PageID?)
    func clearDigest(project: PageID?) async throws -> String
    func offer(_ title: String, action: @escaping @MainActor () -> Void)
}

/// Typed host navigation and read-only settings handoff for the shared Project Info surface.
@MainActor
package protocol ProjectInfoDesk: AnyObject, Sendable {
    func keep(_ projects: Set<PageID>)
    func reread()
    func openProject(_ project: PageID)
    func openSettings(project: PageID)
    func offer(_ title: String, action: @escaping @MainActor () -> Void)
}
