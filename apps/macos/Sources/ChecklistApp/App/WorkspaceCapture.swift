import ChecklistTransport
import SwiftUI

struct WorkspaceCapture: View {
    let watcher: WatchModel
    let presentation: CapturePresentation
    let open: (WatchID) -> Void
    let close: () -> Void

    var body: some View {
        if let client = watcher.client, watcher.available {
            TicketCaptureView(client: client, projects: projects, presentation: presentation, open: open, close: close)
                .id(ObjectIdentifier(client))
        } else {
            ContentUnavailableView("Capture unavailable", systemImage: "wifi.slash",
                                   description: Text("Connect to Checklist before creating a ticket."))
        }
    }

    private var projects: [CaptureProject] {
        (watcher.projects.value ?? []).map { row in
            CaptureProject(id: row.id.project, title: row.title, archived: row.value["archived"].bool == true,
                           captureDefaults: row.value["capture_defaults"])
        }
    }
}

struct FloatingCapture: View {
    let watcher: WatchModel
    let inputs: QuickCaptureInput
    let editor: CaptureLifecycle
    let open: (WatchID) -> Void
    let close: () -> Void
    @AppStorage("checklist.textScale", store: .standard) private var textScale = 1.0

    var body: some View {
        let scale = WorkspaceTextScale.adjusted(textScale)
        WorkspaceCapture(watcher: watcher, presentation: presentation, open: open, close: close)
            .frame(minWidth: 490, minHeight: 420)
            .font(.system(size: TextRole.body.size * scale))
            .environment(\.checklistTextScale, scale)
    }

    private var presentation: CapturePresentation {
        CapturePresentation(initialProject: watcher.selectedProject?.project, inputs: inputs.deliveries, lifecycle: editor)
    }
}
