import ChecklistSharedWeb

package enum PeopleSheetKind: String, Sendable {
    case sendNote = "send_note"
    case grant, rename, revoke
}

package enum PeopleComputerAction: String, Sendable {
    case grant, rename, revoke
}

package enum PeopleNameSource: String, Sendable {
    case verified, reported, unknown
}

/// A ticket here always belongs to the displayed session's open Received group.
package struct PeopleNoteTarget: Equatable, Sendable {
    package let project: PageID
    package let session: PageID
    package let ticket: PageID?
    package let sessionLabel: String

    package init(project: PageID, session: PageID, ticket: PageID?, sessionLabel: String) {
        self.project = project
        self.session = session
        self.ticket = ticket
        self.sessionLabel = sessionLabel
    }
}

package struct PeopleComputerTarget: Equatable, Sendable {
    package let action: PeopleComputerAction
    package let project: PageID
    package let machine: PageID
    package let session: PageID
    package let label: String
    package let nameSource: PeopleNameSource
}

@MainActor
package protocol PeopleNavigationDesk: AnyObject, Sendable {
    func keep(_ projects: Set<PageID>)
    func reread()
    func offer(_ title: String, action: @escaping @MainActor () -> Void)
    func revalidateProject(_ project: PageID) async throws
    func revalidateTicket(_ ticket: PageID, in project: PageID) async throws
    func openProject(_ project: PageID)
    func openTicket(_ ticket: PageID, in project: PageID)
}

@MainActor
package protocol ActivityDesk: PeopleNavigationDesk {}

@MainActor
package protocol PeopleDesk: PeopleNavigationDesk {
    func sheets() async -> Set<String>
    func revalidateTriage(_ triage: PageID, in project: PageID) async throws
    func revalidateWork(session: PageID, in project: PageID) async throws
    func revalidateNote(_ target: PeopleNoteTarget) async throws
    func revalidateComputer(_ target: PeopleComputerTarget) async throws
    func openTriage(_ triage: PageID, in project: PageID)
    func openWork(session: PageID, in project: PageID)
    func openComposer(_ target: PeopleNoteTarget) throws
    func openComputerControl(_ target: PeopleComputerTarget) throws
}

/// A host without a fresh lookup cannot open a destination. In particular, never
/// turn a scoped Received reply into a general message through a legacy sheet.
package extension PeopleNavigationDesk {
    func revalidateProject(_ project: PageID) async throws { throw PageRefusal() }
    func revalidateTicket(_ ticket: PageID, in project: PageID) async throws { throw PageRefusal() }
}

package extension PeopleDesk {
    func revalidateTriage(_ triage: PageID, in project: PageID) async throws { throw PageRefusal() }
    func revalidateWork(session: PageID, in project: PageID) async throws { throw PageRefusal() }
    func revalidateNote(_ target: PeopleNoteTarget) async throws { throw PageRefusal() }
    func revalidateComputer(_ target: PeopleComputerTarget) async throws { throw PageRefusal() }
    func openComposer(_ target: PeopleNoteTarget) throws { throw PageRefusal() }
    func openComputerControl(_ target: PeopleComputerTarget) throws { throw PageRefusal() }
}

@MainActor
protocol PeopleSurface: PageSurface {
    var scopeGeneration: Int { get }
}

extension PeopleSurface {
    func authorizedProject(_ request: PageRequest) throws -> PageID {
        let project = PageID(request.text("project_id"))
        guard projects.contains(where: { PageID($0.id) == project }) else { throw PageRefusal() }
        return project
    }

    func offeredAction(_ request: PageRequest) -> @MainActor () -> Void {
        let generation = scopeGeneration
        return { [weak self] in
            Task { @MainActor [weak self] in
                guard self?.scopeGeneration == generation else { return }
                _ = try? await self?.perform(request)
            }
        }
    }
}
