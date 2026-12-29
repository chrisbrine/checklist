import ChecklistTestFixtures
import ChecklistOwner
import Foundation
import XCTest
@testable import ChecklistProjectSettings
@testable import ChecklistTransport

final class ProjectOperationTests: XCTestCase {
    private func holdRestore(_ fixture: ProjectSettingsFixture, at path: String) -> Record<LoopbackHTTPS.Reply> {
        let replies = Record<LoopbackHTTPS.Reply>()
        fixture.configure { request, reply in
            if request.path == "/v1/projects" {
                var row = ProjectSettingsFixture.row()
                row["archived"] = true
                reply.json(["data": ["projects": [row]]], headers: ProjectSettingsFixture.noStore)
                return true
            }
            guard request.path == path else { return false }
            _ = replies.add(reply)
            return true
        }
        return replies
    }

    @MainActor
    func testHeldRestoreUsesTheDisplayedRevisionAndSendsOnce() async throws {
        let fixture = try ProjectSettingsFixture()
        let path = "/v1/commands/project_archive"
        let replies = holdRestore(fixture, at: path)
        try await fixture.run { channel in
            let project = ProjectSettingsFixture.project
            let displayed = try await channel.project(project)
            XCTAssertEqual(displayed["archived"].bool, true)
            let basis = try ProjectRevision(displayed, project: project)
            let command = ProjectCommand.archive(basis, archived: false)
            let model = ProjectOperation()
            var revisions = [Int64?]()
            let press = { @MainActor in
                model.run(channel.client, start: { try await ProjectStep.send(command, through: $0) }) { result in
                    revisions.append(result["revision"].integer)
                }
            }
            fixture.device.permit()
            press()
            let deadline = ContinuousClock.now + .seconds(3)
            while replies.values.isEmpty && ContinuousClock.now < deadline {
                try await Task.sleep(for: .milliseconds(10))
            }
            let reply = try XCTUnwrap(replies.values.first)
            XCTAssertTrue(model.blocked)
            press()
            XCTAssertTrue(revisions.isEmpty)
            let request = try XCTUnwrap(fixture.posts(path).first)
            XCTAssertEqual(request.fields["project_id"] as? String, project)
            XCTAssertEqual(request.fields["expected_revision"] as? Int, 7)
            XCTAssertEqual(request.fields["archived"] as? Bool, false)
            let id = try XCTUnwrap(request.headers["checklist-command-id"])
            let held = try await fixture.client.pendingCommandIDs()
            XCTAssertEqual(held, [id])
            _ = fixture.command(request, reply, data: ProjectSettingsFixture.row(8))
            try await settled(model)
            XCTAssertEqual(revisions, [8])
            XCTAssertTrue(model.canDismiss)
            let pending = try await fixture.client.pendingCommandIDs()
            XCTAssertTrue(pending.isEmpty)
        }
        XCTAssertEqual(fixture.posts(path).count, 1)
        XCTAssertEqual(fixture.posts("/v1/command-admissions").count, 1)
    }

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
