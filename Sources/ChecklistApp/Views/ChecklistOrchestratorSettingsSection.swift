import SwiftUI

struct ChecklistOrchestratorSettingsSection: View {
    @EnvironmentObject private var store: ChecklistStore
    @State private var revision: Int?
    @State private var designation: [String: Any]?
    @State private var sessionID = ""
    @State private var error: String?

    private var trimmedID: String {sessionID.trimmingCharacters(in:.whitespacesAndNewlines)}
    private var changeBlockReason: String? {
        store.writeBlockReason ?? (revision == nil ? "Load the current designation before saving." : nil)
    }

    var body: some View {
        Section("Checklist orchestrator") {
            Text("Designate one connected worker to use agent commands in every project, including archived projects. Copy the exact session ID from the orchestrator’s service_info.")
                .checklistFont(.callout).foregroundStyle(Color.checklistSecondaryText)
            if let designation {
                LabeledContent("Designated session",value:designation["label"] as? String ?? "")
                Text(designation["session_id"] as? String ?? "").textSelection(.enabled)
                if designation["active"] as? Bool != true {
                    Text("Access ended. To grant access again, reconnect the conversation and designate it again.")
                        .checklistFont(.callout)
                }
                Button("Revoke access",role:.destructive) {save(action:"revoke")}
                    .checklistDisabled([(changeBlockReason != nil,changeBlockReason ?? "")])
            } else if revision != nil {
                Text("No session designated").foregroundStyle(Color.checklistSecondaryText)
            }
            TextField("Native session ID",text:$sessionID)
                .accessibilityIdentifier("checklistOrchestratorSessionID")
            Button(designation == nil ? "Designate orchestrator" : "Update designation") {
                save(action:"designate")
            }.checklistDisabled([(changeBlockReason != nil,changeBlockReason ?? ""),
                                 (trimmedID.isEmpty,"Enter the exact native session ID.")])
            if let error {
                Text(error).checklistFont(.callout)
                Button("Reload designation") {Task {await load()}}
            }
        }
        .task(id:store.storeIncarnation) {await load()}
        .onChange(of:store.connected) {_,connected in
            if connected {Task {await load()}}
        }
    }

    private func load() async {
        let scope = store.storeIncarnation
        do {
            let value = try await store.actionPreRead("checklist_orchestrator_get",[:])
            guard scope == store.storeIncarnation else {return}
            accept(value)
        } catch {
            guard scope == store.storeIncarnation,!(error is CancellationError) else {return}
            self.error = PlainError.text(error)
        }
    }

    private func accept(_ value: [String:Any]) {
        revision = value["revision"] as? Int
        designation = value["designation"] as? [String:Any]
        error = nil
    }

    private func save(action: String) {
        guard changeBlockReason == nil,let revision else {return}
        let scope = store.storeIncarnation
        var params: [String:Any] = ["action":action,"expected_revision":revision]
        if action == "designate" {params["session_id"] = trimmedID}
        store.run("checklist_orchestrator_set",params, failure:{ failure in
            guard scope == store.storeIncarnation else {return}
            error = PlainError.text(failure)
        },alertsOnRefusal:false,completion:{ value in
            guard scope == store.storeIncarnation else {return}
            accept(value)
            sessionID = ""
        })
    }
}
