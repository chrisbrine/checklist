import AppKit
import SwiftUI

@main
struct ChecklistApp: App {
    @State private var connection = ConnectionModel(
        group: Bundle.main.object(forInfoDictionaryKey: "ChecklistKeychainAccessGroup") as? String ?? ""
    )
    @State private var watcher = WatchModel()
    @State private var inbox = OwnerInboxModel()

    var body: some Scene {
        Window("Checklist", id: "checklist") {
            Group {
                if watcher.available {
                    OwnerWorkspace(watcher: watcher, inbox: inbox, connectionLabel: connection.status)
                } else {
                    ConnectionView(connection: connection)
                }
            }
            .frame(minWidth: 600, minHeight: 440)
            .task {
                connection.watcher = watcher
                connection.inbox = inbox
                await connection.resume()
            }
            .onChange(of: connection.streamStatus) { _, phase in watcher.connectionStatus(phase) }
        }
        .defaultSize(width: 1100, height: 740)

        Settings {
            ConnectionView(connection: connection)
                .frame(width: 640, height: 540)
        }
    }
}
