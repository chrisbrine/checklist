import AppKit
import ChecklistPreferences
import ChecklistProjectSettings
import ChecklistTransport
import SwiftUI

@main
enum ChecklistMain {
    @MainActor
    static func main() {
        let command = CommandLine.arguments.dropFirst().first
        if MachineApprovalCommand.handles(command) { MachineApprovalCommand.run() }
        guard OwnerFileStoreCheck.handles(command) || OwnerKeyPreparation.handles(command) else {
            ChecklistApp.main()
            return
        }
        Task { @MainActor in
            if let status = await OwnerFileStoreCheck.requestedStatus() { exit(status) }
            if let status = await OwnerKeyPreparation.runIfRequested() { exit(status) }
            exit(1)
        }
        dispatchMain()
    }
}

@MainActor
final class ChecklistAppDelegate: NSObject, NSApplicationDelegate {
    var quickCapture: QuickCaptureController? {
        didSet {
            guard let quickCapture, !queuedFiles.isEmpty else { return }
            quickCapture.show(files: queuedFiles)
            queuedFiles = []
        }
    }
    private var queuedFiles: [URL] = []
    var dock: NeedsYouDock?

    func application(_ application: NSApplication, open urls: [URL]) {
        let files = urls.filter(\.isFileURL)
        guard !files.isEmpty else { return }
        if let quickCapture { quickCapture.show(files: files) }
        else { queuedFiles.append(contentsOf: files) }
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        AnswerQuit.ask(sender) { [quickCapture] in quickCapture?.prepareToQuit(sender) ?? .terminateNow }
    }

    func applicationDockMenu(_ sender: NSApplication) -> NSMenu? { dock?.menu }

    /// A press on the Dock icon moves nothing while a window is open.
    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        hasVisibleWindows || dock?.openWaiting() != true
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }
}

struct ChecklistApp: App {
    @NSApplicationDelegateAdaptor(ChecklistAppDelegate.self) private var delegate
    @Environment(\.openWindow) private var openWindow
    @State private var runtime = ChecklistRuntime()

    var body: some Scene {
        Window("Checklist", id: "checklist") { workspace() }
            .defaultSize(width: 1100, height: 740)
            .commands { WorkspaceCommands(runtime: runtime) }

        WindowGroup("Checklist", id: WorkspaceWindowRegistry.sceneID, for: UUID.self) { $windowID in
            workspace(windowID)
        } defaultValue: { UUID() }
        .defaultSize(width: 1100, height: 740)

        Settings {
            WorkspaceSettings(runtime: runtime, modal: false)
                .frame(width: 740, height: 640)
        }
    }

    private func workspace(_ id: UUID? = nil) -> some View {
        WorkspaceWindowScene(registry: runtime.windows, windowID: id) { state in
            let refreshID = state.watcher.integrationInvalidationID
            WorkspaceRoot(runtime: runtime, state: state)
                .environment(\.projectIntegrations, .init(refreshID: refreshID) { project, client in
                    AnyView(ProjectIntegrationsView(project: project, client: client, refreshID: refreshID))
                })
                .task { await runtime.start(delegate: delegate) { openWindow(id: "checklist") } }
        }
    }
}
