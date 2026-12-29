import ChecklistOwner
import ChecklistTransport
import SwiftUI

struct DesignationSettingsView: View {
    let client: StorageClient
    @State private var action = StorageAction()
    @State private var projection: WatchValue = .null
    @State private var loading = false
    @State private var error: String?

    var body: some View {
        Section("Installation orchestrator") {
            if let error { Text(error) }
            if projection != .null {
                LabeledContent("Designation", value: title)
            }
            Button("Reload designation", action: reload).disabled(loading)
            if projection["designation"]["session_id"].string != nil {
                Button("Revoke designation…", action: confirmRevoke).disabled(action.busy || action.pendingCommand != nil)
            }
            StorageActionStatus(action: action, client: client)
        }
        .task { await refresh() }
        .onChange(of: action.result) { _, _ in
            if action.result?.succeeded == true { reload() }
        }
        .storageConfirmation(action, client: client)
    }

    private func reload() { Task { await refresh() } }

    private func confirmRevoke() {
        action.ask("Revoke orchestrator designation?", "This removes the current installation designation.") {
            try OrchestratorDesignation.revoke(projection)
        }
    }

    private var title: String {
        let designation = projection["designation"]
        guard let name = designation.text("label", "session_id") else { return "No designation" }
        return designation["active"].bool == true ? name : "\(name) (inactive)"
    }

    private func refresh() async {
        guard !loading else { return }
        loading = true
        defer { loading = false }
        do {
            projection = try await client.read(["v1", "orchestrator"])
            error = nil
        } catch { self.error = storageError(error) }
    }
}

enum OrchestratorDesignation {
    static func revoke(_ current: WatchValue) throws -> StorageIntent {
        guard let revision = current["revision"].integer, revision > 0,
              current["designation"]["session_id"].string?.isEmpty == false else { throw ClientError.stale }
        return try StorageIntent("checklist_orchestrator_set",
                                 fields: ["action": .string("revoke"), "expected_revision": .integer(revision)],
                                 check: .init(path: ["v1", "orchestrator"], field: ["revision"], value: .integer(revision)))
    }
}
