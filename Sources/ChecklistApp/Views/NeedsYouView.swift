import SwiftUI

struct NeedsYouView: View {
    @EnvironmentObject var store: ChecklistStore
    @Environment(\.openSettings) private var openSettings
    @AppStorage("settingsSection") private var settingsSection = "general"
    @State private var selected = 0
    @State private var showSnoozed = false
    @State private var requestScrollID: RecordIdentity?
    @State private var taskScrollID: RecordIdentity?
    @State private var backupNote: Record?
    var requests: [Record] {selected == 0 ? store.workspaceRows : []}
    var yourTasks: [Record] {selected == 1 ? store.workspaceRows : []}
    private var standaloneBackupNotices: [Record] {
        store.backupAttentionItems.filter { attention in
            guard let requestID = attention.values["request_id"] as? String else {return true}
            return !requests.contains { RecordIdentity($0.id) == RecordIdentity(requestID) }
        }
    }
    var body: some View {
        let _ = NativeRenderMetrics.body(.needsYou)
        VStack(alignment: .leading, spacing: Spacing.section) {
            Text("Needs You").checklistFont(.pageTitle)
            ForEach(Array(standaloneBackupNotices.enumerated()),id: \.offset) { _,attention in
                backupNotice(attention, insideRequest: false)
                    .checklistCard(padding: Spacing.group)
            }
            Picker("View", selection: $selected) { Text("Requests · \(requests.count)").tag(0); Text("Your tickets · \(yourTasks.count)").tag(1) }.pickerStyle(.segmented).tint(.checklistAccent).checklistActionScroll()
            if selected == 0 {
                Toggle("Show snoozed requests", isOn: $showSnoozed).toggleStyle(.checkbox).checklistFont(.micro)
                WorkspacePagingControls()
                if requests.isEmpty {
                    if standaloneBackupNotices.isEmpty {
                        WorkspaceListState(symbol: "checkmark.bubble", emptyTitle: "You're all caught up", emptyDetail: "Agent questions, file requests and approvals will appear here.")
                    }
                }
                else {
                    ScrollView {
                        LazyVStack(spacing: Spacing.small) {
                            ForEach(requests, id: \.workspaceIdentity) { request in
                                requestRow(request)
                            }
                        }.scrollTargetLayout()
                    }.scrollPosition(id: $requestScrollID, anchor: .top)
                }
            } else {
                WorkspacePagingControls()
                if yourTasks.isEmpty { WorkspaceListState(symbol: "person.crop.circle.badge.checkmark", emptyTitle: "No tickets assigned to you", emptyDetail: "Tickets assigned to you stay separate from questions agents need answered.") }
                else { ScrollView { LazyVStack { ForEach(yourTasks, id: \.workspaceIdentity) { TaskRow(task: $0) } }.scrollTargetLayout() }.scrollPosition(id: $taskScrollID, anchor: .top) }
            }
        }.padding(Spacing.page)
        .focusedSceneValue(\.checklistTicketOrder, selected == 1 ? yourTasks.map(\.id) : [])
        .onAppear {store.configureWorkspace(surface:selected == 0 ? "requests" : "human_tasks",archived:showSnoozed)}
        .onChange(of:selected) {_,value in store.configureWorkspace(surface:value == 0 ? "requests" : "human_tasks",archived:showSnoozed)}
        .onChange(of:showSnoozed) {_,value in store.configureWorkspace(archived:value)}
        .sheet(item: $backupNote) { reference in
            BackupAttentionNoteView(reference: reference).environmentObject(store)
        }
    }

    private func requestRow(_ request: Record) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Button { store.open(.request(request.id)) } label: {
                AccessibleHStack(alignment: .top, spacing: Spacing.control) {
                    Image(systemName: "bubble.left.and.bubble.right").checklistFont(.subheading).foregroundStyle(.orange).padding(.top, Spacing.tight)
                    VStack(alignment: .leading, spacing: Spacing.small) {
                        Text(request.string("title")).checklistFont(.bodyStrong).frame(maxWidth: .infinity, alignment: .leading)
                        AccessibleHStack(spacing: Spacing.small) {
                            Text(store.projectName(request.string("project_id")))
                            Text(RequestRowPresentation.ticketLabel(request,task:store.task(request.string("task_id"))))
                                .foregroundStyle(request.bool("blocking") ? .orange : Color.checklistSecondaryText)
                            Spacer(minLength:0)
                            RequestAgeLabel(request:request)
                        }.checklistFont(.micro).foregroundStyle(Color.checklistSecondaryText)
                        AccessibleHStack(spacing: Spacing.compact) {
                            ForEach(RequestRowPresentation.capabilities(request)) { capability in
                                Label(capability.rawValue,systemImage:capability.symbol)
                                    .checklistFont(.micro).padding(.horizontal,Spacing.small).padding(.vertical,Spacing.tight)
                                    .background(.primary.opacity(0.05),in:Capsule())
                            }
                        }
                        Text("Requested by \(requesterLabel(request))").checklistFont(.micro).foregroundStyle(Color.checklistSecondaryText)
                    }
                    Image(systemName: "chevron.right").checklistFont(.micro).foregroundStyle(Color.checklistSecondaryText)
                }
            }.buttonStyle(.checklistRow)
            if let attention = store.missingAttachmentAttention,
               RecordIdentity(attention.string("request_id")) == RecordIdentity(request.id) {
                Divider()
                backupNotice(attention, insideRequest: true)
            }
        }.checklistCard(padding: Spacing.group)
    }

    private func backupNotice(_ attention: Record, insideRequest: Bool) -> some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            Label(StorageSettingsSummary.backupAttentionTitle(attention.values), systemImage: "externaldrive.badge.exclamationmark")
                .checklistFont(.bodyStrong)
            if attention.string("reason") != "file_missing" {
                Text(attention.string("next_step")).checklistFont(.callout)
            }
            AccessibleHStack(spacing: Spacing.control) {
                if let taskID = attention.values["task_id"] as? String {
                    Button("Open affected ticket") { store.open(.task(taskID)) }
                }
                if !insideRequest, let requestID = attention.values["request_id"] as? String {
                    Button("Show agent request") { store.open(.request(requestID)) }
                } else if let noteID = attention.values["note_id"] as? String,
                          let noteProject = attention.values["note_project_id"] as? String {
                    Button("Show agent note") { backupNote = Record(values: ["id":noteID,"project_id":noteProject]) }
                }
                Button("Open Storage settings") {
                    settingsSection = "storage"
                    openSettings()
                }
                if let failure = attention.values["failure_id"] as? String {
                    Button("Dismiss") { store.run("backup_attention_dismiss", ["failure_id":failure], success: "Backup notice dismissed") }
                        .checklistDisabled([(store.writeBlockReason != nil,store.writeBlockReason ?? "")])
                }
            }
        }.frame(maxWidth: .infinity, alignment: .leading)
    }
    func requesterLabel(_ request: Record) -> String {
        let explicit = request.string("requester_label")
        if !explicit.isEmpty && UUID(uuidString: explicit) == nil { return explicit }
        let id = request.string("requester_session_id")
        if id == "human" { return "You" }
        if let session = store.sessions.first(where: { $0.id == id }) {
            let label = session.string("native_conversation_title", fallback: session.string("label"))
            if !label.isEmpty && UUID(uuidString: label) == nil { return label }
        }
        return id.isEmpty ? "Agent" : "Agent · " + String(id.prefix(8))
    }

}

private struct BackupAttentionNoteView: View {
    @EnvironmentObject var store: ChecklistStore
    @Environment(\.dismiss) private var dismiss
    let reference: Record
    @State private var note: Record?
    @State private var failure: String?

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            Text("Agent note").checklistFont(.pageTitle)
            if let note {
                Text(note.string("author_display", fallback: "Agent")).checklistFont(.bodyStrong)
                ScrollView {
                    Text(note.string("body")).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
                }.frame(minHeight:120, maxHeight:360)
            } else if let failure {
                Text(failure)
            } else {
                ProgressView("Loading note")
            }
            Button("Close") { dismiss() }.keyboardShortcut(.cancelAction)
        }.padding(Spacing.page).frame(width: 480)
        .task {
            do {
                let reply = try await store.request("workspace_page", [
                    "surface":"record","record_id":reference.id,"project_id":reference.string("project_id")
                ])
                guard !Task.isCancelled else { return }
                let rows = (reply["rows"] as? [[String:Any]] ?? []).map { Record(values: $0) }
                note = rows.first { $0.id == reference.id && $0.string("record_type") == "message" && $0.string("origin") == "agent" }
                if note == nil { failure = "This agent note is no longer available." }
            } catch {
                if !Task.isCancelled { failure = PlainError.text(error) }
            }
        }
    }
}

private struct RequestAgeLabel: View {
    let request: Record
    var body: some View {
        // A UI timeline keeps visible ages useful without polling the service or running work.
        TimelineView(.periodic(from:.now,by:60)) { context in
            Text(RequestRowPresentation.age(request,now:context.date))
                .help(request.string("created_at").isEmpty ? "Creation time was not recorded" : "Created \(relativeTime(request.string("created_at")))")
        }
    }
}
