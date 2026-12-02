import AppKit
import SwiftUI

@main
struct ChecklistApp: App {
    @State private var connection = ConnectionModel(
        group: Bundle.main.object(forInfoDictionaryKey: "ChecklistKeychainAccessGroup") as? String ?? ""
    )

    var body: some Scene {
        Window("Connection", id: "checklist") {
            ConnectionView(connection: connection)
                .frame(minWidth: 600, minHeight: 440)
                .task { await connection.resume() }
        }
        .defaultSize(width: 820, height: 620)

        Settings {
            ConnectionView(connection: connection)
                .frame(width: 640, height: 540)
        }
    }
}
