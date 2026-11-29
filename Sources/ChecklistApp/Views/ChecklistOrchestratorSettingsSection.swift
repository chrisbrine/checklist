import SwiftUI

struct ChecklistOrchestratorSettingsSection: View {
    @EnvironmentObject private var store: ChecklistStore
    @State private var revision: Int?
    @State private var designation: [String: Any]?
    @State private var error: String?

    private var changeBlockReason: String? {
        store.writeBlockReason ?? (revision == nil ? "Load the current designation before saving." : nil)
    }

    var body: some View {
        Section("Checklist orchestrator") {
            if let designation {
                LabeledContent("Designated session",value:designation["label"] as? String ?? "")
                Text(designation["session_id"] as? String ?? "").textSelection(.enabled)
                if let answer = designation["owner_confirmation"] as? [String:Any],
                   let text = answer["answer_text"] as? String,let time = answer["answered_at"] as? String {
                    LabeledContent("Owner answer",value:text).textSelection(.enabled)
                    if let date = ISO8601DateFormatter().date(from:time) {
                        LabeledContent("Answered") {Text(date,format:.dateTime.year().month().day().hour().minute().second())}
                    }
                }
                if designation["active"] as? Bool != true {
                    Text("Access ended. The conversation can reapply its owner answer after reconnecting.")
                        .checklistFont(.callout)
                }
                Button("Revoke access",role:.destructive) {revoke()}
                    .checklistDisabled([(changeBlockReason != nil,changeBlockReason ?? "")])
            } else if revision != nil {
                Text("No session designated").foregroundStyle(Color.checklistSecondaryText)
            }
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

    private func revoke() {
        guard changeBlockReason == nil,let revision else {return}
        let scope = store.storeIncarnation
        store.run("checklist_orchestrator_set",["action":"revoke","expected_revision":revision],failure:{ failure in
            guard scope == store.storeIncarnation else {return}
            error = PlainError.text(failure)
        },alertsOnRefusal:false,completion:{ value in
            guard scope == store.storeIncarnation else {return}
            accept(value)
        })
    }
}
