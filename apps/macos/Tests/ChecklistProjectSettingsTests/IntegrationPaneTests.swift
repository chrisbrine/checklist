import ChecklistTestFixtures
import AppKit
import ChecklistStyle
import SwiftUI
import XCTest
@testable import ChecklistProjectSettings
@testable import ChecklistTransport

@MainActor
final class IntegrationPaneTests: XCTestCase {
    func testProjectSettingsAndRequirementsOpenTheSharedPresenterWithoutASelector() async throws {
        let fixture = try ProjectSettingsFixture()
        fixture.configure { _, _ in false }
        let project = try ProjectSettingsFixture.wire(ProjectSettingsFixture.row())
        try await fixture.run { channel in
            for requirements in [false, true] {
                var presented = false
                let sheet = ProjectSettingsSheet(project: project, client: channel.client, openRequirements: requirements)
                    .environment(\.administrationPresenter, { request in
                        XCTAssertEqual(request.place, requirements ? .requirements : .settings)
                        XCTAssertEqual(request.project, ProjectSettingsFixture.project)
                        XCTAssertEqual(request.client, ObjectIdentifier(channel.client))
                        presented = true
                        return AnyView(Text("Project editor"))
                    })
                let host = NSHostingView(rootView: sheet)
                XCTAssertGreaterThan(host.fittingSize.height, 0)
                host.frame.size = host.fittingSize
                host.layoutSubtreeIfNeeded()
                XCTAssertTrue(presented)
            }
        }
    }

    func testProjectSettingsHandsCurrentProjectAndOwnerClientToNativeIntegrations() async throws {
        let fixture = try ProjectSettingsFixture()
        fixture.configure { _, _ in false }
        let project = try ProjectSettingsFixture.wire(ProjectSettingsFixture.row())
        try await fixture.run { channel in
            var rendered = false
            let panel = ProjectIntegrationPane(project: project, client: channel.client)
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
        let project = WatchValue.object(["id": .string("p")])
        let host = NSHostingView(rootView: ProjectIntegrationPane(project: project, client: nil)
            .environment(\.projectIntegrations, .init(refreshID: UUID()) { _, _ in
                XCTFail("No owner session")
                return AnyView(EmptyView())
            }))
        XCTAssertGreaterThan(host.fittingSize.height, 0)
    }
}
