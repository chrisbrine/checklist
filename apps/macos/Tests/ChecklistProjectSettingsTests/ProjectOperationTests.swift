import ChecklistOwner
import Foundation
import XCTest
@testable import ChecklistProjectSettings
@testable import ChecklistTransport

final class ProjectOperationTests: XCTestCase {
    @MainActor
    func testAcceptedOperationCannotDismissUntilReceiptIsTerminal() async throws {
        let fixture = try ProjectSettingsFixture()
        let admitted = Record<String>()
        let lookups = Record<Int>()
        fixture.configure { request, reply in
            if request.path == "/v1/projects" {
                fixture.catalog(reply)
                return true
            }
            if request.path == "/v1/commands/project_icon_clear", let id = request.headers["checklist-command-id"] {
                _ = admitted.add(id)
                return fixture.command(request, reply, pending: true)
            }
            guard let id = admitted.values.first, request.path == "/v1/commands/" + id else { return false }
            if lookups.add(1) == 1 {
                reply.json(202, ["command_id": id, "command_outcome": "accepted",
                                 "operation_id": ProjectSettingsFixture.operationID], headers: ProjectSettingsFixture.noStore)
            } else {
                ProjectSettingsFixture.committed(id, reply: reply, data: ProjectSettingsFixture.row(8))
            }
            return true
        }
        try await fixture.run { channel in
            let model = ProjectOperation()
            let project = ProjectSettingsFixture.project
            let basis = try ProjectRevision(ProjectSettingsFixture.wire(ProjectSettingsFixture.row()), project: project)
            var terminalRevision: Int64?
            fixture.device.permit()
            model.run(channel.client, start: { current in
                try await ProjectStep.send(.bound("project_icon_clear", basis), through: current)
            }) { terminalRevision = $0["revision"].integer }
            XCTAssertFalse(model.canDismiss)
            try await settled(model)
            XCTAssertFalse(model.canDismiss)
            XCTAssertNotNil(model.waiting)
            XCTAssertNil(terminalRevision)
            model.recover(channel.client)
            try await settled(model)
            XCTAssertFalse(model.canDismiss)
            XCTAssertNotNil(model.waiting)
            model.recover(channel.client)
            try await settled(model)
            XCTAssertTrue(model.canDismiss)
            XCTAssertEqual(terminalRevision, 8)
        }
        XCTAssertEqual(fixture.posts("/v1/commands/project_icon_clear").count, 1)
    }

    @MainActor
    func testConcurrentSettingsWindowsKeepBothExactTaxonomyReads() async throws {
        let fixture = try ProjectSettingsFixture()
        let pending = Record<LoopbackHTTPS.Reply>()
        let project = ProjectSettingsFixture.project
        fixture.configure { request, reply in
            guard request.path == "/v1/projects/" + project + "/taxonomy" else { return false }
            if pending.add(reply) == 2 {
                for response in pending.values {
                    response.json(["data": ["revision": 8]], headers: ProjectSettingsFixture.noStore)
                }
            }
            return true
        }
        try await fixture.run { channel in
            let first = ProjectOperation()
            let second = ProjectOperation()
            let a = try await first.channel(for: channel.client)
            let b = try await second.channel(for: channel.client)
            async let left = a.read("taxonomy", project: project)
            async let right = b.read("taxonomy", project: project)
            let revisions = try await [left["revision"].integer, right["revision"].integer]
            XCTAssertEqual(revisions, [8, 8])
        }
    }

    @MainActor
    private func settled(_ model: ProjectOperation) async throws {
        let deadline = ContinuousClock.now + .seconds(3)
        while model.busy {
            guard ContinuousClock.now < deadline else { throw ClientError.offline }
            try await Task.sleep(for: .milliseconds(10))
        }
    }
}
