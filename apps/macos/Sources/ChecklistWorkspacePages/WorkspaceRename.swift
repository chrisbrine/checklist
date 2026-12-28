import ChecklistOverview
import ChecklistOwner
import ChecklistSharedWeb
import ChecklistTransport
import ChecklistWorkspacePeople
import SwiftUI

/// A rename is for the reported physical computer. A page can only ask to open this native dialog.
@MainActor
package final class WorkspaceRename {
    private let access: WorkspaceAccess
    private let target: PeopleComputerTarget
    private let selection: AgentSelection
    private let scope: InstallationScope
    private let grant: WatchValue
    private let computer: String
    var label: String { target.label }

    init(access: WorkspaceAccess, target: PeopleComputerTarget, selection: AgentSelection) async throws {
        guard let host = selection.computer.physicalComputerID else { throw PageRefusal() }
        self.access = access
        self.target = target
        self.selection = selection
        self.computer = host
        self.grant = try access.row(target.project).value["grant_generation"]
        self.scope = try await access.scope(target.project)
        try await verify()
    }

    private func verify() async throws {
        guard let reads = access.reads, try await access.scope(target.project) == scope else { throw PageRefusal() }
        let issuer = try await AgentComputerAction.issuer(reads: reads, selection: selection, generation: grant.display)
        let fresh = try await access.overview(PageID(selection.sessionID), in: target.project)
        let row = try access.row(target.project)
        guard issuer.opaqueID == target.machine.text.opaqueID, fresh.computer.physicalComputerID == computer,
              fresh.computer.label.opaqueID == label.opaqueID, row.value["archived"].bool != true,
              row.value["grant_generation"] == grant, try await access.scope(target.project) == scope else { throw PageRefusal() }
    }

    func command(_ name: String) throws -> MachineAdministration {
        try .rename(computer: computer, name: name)
    }

    struct Pending {
        let id: String
        let name: String
    }

    func previous() async throws -> Pending? {
        guard try await access.scope(target.project) == scope else { throw PageRefusal() }
        let feature = try command(label).intent().target
        guard let pending = try await access.client.featureCommand(for: feature) else { return nil }
        let fields = try JSONDecoder().decode(WatchValue.self, from: pending.arguments)
        let name = try fields.requiredText("name")
        guard try fields == .object(command(name).arguments) else { throw PageRefusal() }
        return Pending(id: pending.id, name: name)
    }

    func run(name: String, pending: String?) async throws -> OwnerResult {
        let command = try command(name), intent = try command.intent(), client = access.client
        let result: OwnerResult
        if let pending {
            guard let old = try await previous(), old.id == pending, old.name.opaqueID == name.opaqueID else { throw PageRefusal() }
            result = try await .recoverFeature(pending, target: intent.target, using: client)
        } else {
            guard try await previous() == nil else { throw PageRefusal() }
            do {
                let receipt = try await client.sendOwnerCommand(intent, feature: CommandFeature(scope: intent.target)) {
                    try await self.verify()
                }
                result = try await .observe(receipt, feature: intent.target, using: client)
            } catch ClientError.outcomeUnknown(let id) { return .pending(id) }
        }
        if case .committed(let id, let data) = result {
            try command.requireReceipt(data)
            try await client.retireFeature(intent.target, commandID: id)
        }
        return result
    }
}

package struct WorkspaceRenameView: View {
    let rename: WorkspaceRename
    let changed: () -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var name = ""
    @State private var pending: String?
    @State private var issue: String?
    @State private var busy = false
    @State private var ready = false

    package init(rename: WorkspaceRename, changed: @escaping () -> Void) {
        self.rename = rename
        self.changed = changed
    }

    package var body: some View {
        VStack(alignment: .leading) {
            Text("Rename \(rename.label)").font(.title2).accessibilityAddTraits(.isHeader)
            Text("All enrollments on this computer will show the new name.")
            TextField("New name", text: $name).disabled(!ready || pending != nil)
            if let issue { Text(issue) }
            if pending != nil { Text("Waiting for the original result.") }
            controls
        }
        .padding().frame(width: 420).disabled(busy).interactiveDismissDisabled(busy)
        .task { await load() }
    }

    private var controls: some View {
        HStack {
            Button("Close") { dismiss() }.keyboardShortcut(.cancelAction)
            Button(pending == nil ? "Rename computer" : "Check original result") { Task { await run() } }
                .disabled(!ready || (try? rename.command(name)) == nil)
        }
    }

    private func load() async {
        do {
            if let original = try await rename.previous() {
                name = original.name
                pending = original.id
            }
            ready = true
        } catch { issue = ownerIssue(error) }
    }

    private func run() async {
        guard ready, !busy else { return }
        busy = true
        issue = nil
        defer { busy = false }
        do {
            switch try await rename.run(name: name, pending: pending) {
            case .pending(let id): pending = id
            case .committed: dismiss(); changed()
            }
        } catch { issue = ownerIssue(error) }
    }
}
