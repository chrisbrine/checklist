import AppKit
import SwiftUI
import XCTest
@testable import ChecklistProjectSettings
@testable import ChecklistTransport

@MainActor
final class IntegrationPaneTests: XCTestCase {
    func testWorkSettingsHandsCurrentProjectAndOwnerClientToNativeIntegrations() async throws {
        let fixture = try ProjectSettingsFixture()
        fixture.configure { _, _ in false }
        let project = try ProjectSettingsFixture.wire(ProjectSettingsFixture.row())
        try await fixture.run { channel in
            let access = ProjectPanelAccess(project: project, client: channel.client, operation: ProjectOperation(), complete: { _ in })
            var rendered = false
            let panel = ProjectWorkPanel(access: access, initialPage: .integrations)
                .environment(\.projectIntegrations, .init(refreshID: UUID()) { row, client in
                    XCTAssertTrue(client === channel.client)
                    XCTAssertEqual(row["id"].string, ProjectSettingsFixture.project)
                    rendered = true
                    return AnyView(Text("External sources"))
                })
            let host = NSHostingView(rootView: panel)
            XCTAssertGreaterThan(host.fittingSize.height, 0)
            XCTAssertTrue(rendered)
        }
    }

    func testDisconnectedPanelCannotConstructIntegrationControls() {
        let access = ProjectPanelAccess(project: .object(["id": .string("p")]), client: nil,
                                        operation: ProjectOperation(), complete: { _ in })
        let host = NSHostingView(rootView: ProjectWorkPanel(access: access, initialPage: .integrations)
            .environment(\.projectIntegrations, .init(refreshID: UUID()) { _, _ in
                XCTFail("No owner session")
                return AnyView(EmptyView())
            }))
        XCTAssertGreaterThan(host.fittingSize.height, 0)
    }
}
