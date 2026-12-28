@testable import ChecklistSharedWeb
import ChecklistWorkspaceSummary
import Foundation
import XCTest

@MainActor
final class ProjectInfoSurfaceTests: XCTestCase {
    private let alpha = PageProject(id: "alpha", name: "Alpha")
    private let beta = PageProject(id: "beta", name: "Beta")
    private let shaA = String(repeating: "a", count: 64)
    private let shaB = String(repeating: "b", count: 64)

    private func projectPayload(revision: String = "5", icon: String = "null", selector: String? = nil) -> String {
        let sel = selector ?? alpha.selector
        return """
        {"schema_version":1,"item":{"id":"alpha","selector":"\(sel)","name":"Alpha","revision":"\(revision)","archived":false,
        "brief":"Guide","pinned_decisions":[{"id":"p1","text":"One path"}],"icon":\(icon),"key_prefix":"AL","symbol":"folder",
        "origin":"Checklist","workspace_label":"Main","required_gates":["review"],"overrides":[],"cleanup":["15 days"]}}
        """
    }

    func testClosedRoutesIndependentPartRevisionsAndFieldAllowlist() async throws {
        let desk = SpySummaryDesk(), surface = ProjectInfoSurface(project: alpha, desk: desk)
        await surface.prepare()
        let h = SummaryReadHarness(surface: surface)
        XCTAssertEqual(surface.start, ["project": "alpha", "tab": "info"])
        XCTAssertEqual(desk.kept, [PageID("alpha")])

        for path in [
            "/v1/projects/\(alpha.selector)", "/v1/projects/\(alpha.selector)?view=info",
            "/v1/projects/\(alpha.selector)/policy", "/v1/projects/\(alpha.selector)/taxonomy",
        ] {
            XCTAssertTrue(surface.accepts(PageAddress(path, route: try NativeProjection.route(path, in: surface.routes))), path)
        }
        for bad in [
            "/v1/projects/\(alpha.selector)?more=1", "/v1/projects/\(alpha.selector)?view=info&more=1",
            "/v1/projects/\(alpha.selector)/settings", "/v1/projects/\(alpha.selector)/policy?limit=1",
        ] { XCTAssertThrowsError(try NativeProjection.route(bad, in: surface.routes), bad) }
        let foreignRoute = try NativeProjection.route("/v1/projects/\(beta.selector)?view=info", in: surface.routes)
        XCTAssertFalse(surface.accepts(PageAddress("/v1/projects/\(beta.selector)?view=info", route: foreignRoute)))

        try await h.deliver(projectPayload(revision: "5"), path: "/v1/projects/\(alpha.selector)?view=info")
        let policy = #"{"schema_version":1,"item":{"project_id":"alpha","revision":"3","text":"Rule","rules":["Check"],"routing_preset":"std","allowed_providers":["codex"],"roles":[{"role":"review","providers":["codex"],"preferred_provider":"codex"}],"review_batch_policy":"single"}}"#
        let taxonomy = ##"{"schema_version":1,"item":{"project_id":"alpha","revision":"4","statuses":[{"id":"s1","project_id":"alpha","name":"Open","color":"#112233","category":"active","revision":"1","sort_order":"1","retired":false}],"tags":[]}}"##
        try await h.deliver(policy, path: "/v1/projects/\(alpha.selector)/policy")
        try await h.deliver(taxonomy, path: "/v1/projects/\(alpha.selector)/taxonomy")

        do { try await h.deliver(projectPayload(revision: "4"), path: "/v1/projects/\(alpha.selector)?view=info"); XCTFail("Accepted stale revision") } catch {}
        do { try await h.deliver(projectPayload(revision: "6", selector: beta.selector), path: "/v1/projects/\(alpha.selector)?view=info"); XCTFail("Accepted crossed selector") } catch {}
        let badPolicy = #"{"schema_version":1,"item":{"project_id":"alpha","revision":"2","text":"Old","rules":[],"routing_preset":"std","allowed_providers":[],"roles":[],"review_batch_policy":"single"}}"#
        do { try await h.deliver(badPolicy, path: "/v1/projects/\(alpha.selector)/policy"); XCTFail("Accepted stale policy") } catch {}
        for forbidden in ["agent_rule_changes", "settings", "working_directory", "expected_revision", "proof_id"] {
            XCTAssertFalse(surface.replyFields.contains(forbidden), forbidden)
        }
    }

    func testExactIconVersionAndDigestBindingRevokesOnUpdateMalformedOrScopeLoss() async throws {
        let desk = SpySummaryDesk(), surface = ProjectInfoSurface(project: alpha, desk: desk)
        await surface.prepare()
        let h = SummaryReadHarness(surface: surface)
        let exact = try SummaryReadHarness.iconFile(project: alpha, object: "art-1", version: "4", digest: shaA)
        let wrongVersion = try SummaryReadHarness.iconFile(project: alpha, object: "art-1", version: "5", digest: shaA)
        let wrongDigest = try SummaryReadHarness.iconFile(project: alpha, object: "art-1", version: "4", digest: shaB)
        let wrongProject = try SummaryReadHarness.iconFile(project: beta, object: "art-1", version: "4", digest: shaA)
        let attachment = try PageFile(.init(ticket: PageID("t1"), id: PageID("a1"), representation: "original"),
                                      project: alpha, version: "4", digest: shaA)
        XCTAssertFalse(surface.lists(exact))

        try await h.deliver(projectPayload(revision: "5", icon: #"{"object_id":"art-1","version":"4","sha256":"\#(shaA)"}"#),
                            path: "/v1/projects/\(alpha.selector)?view=info")
        XCTAssertTrue(surface.lists(exact))
        XCTAssertFalse(surface.lists(try SummaryReadHarness.iconFile(project: alpha, object: "other", version: "4", digest: shaA)))
        let media = "checklist-app://localhost/v1/web/projects/\(alpha.selector)/media/r/i/t/f?object_version=4&sha256=\(shaA)"
        XCTAssertFalse(surface.lists(PageFile(try AssetKey(try XCTUnwrap(URL(string: media)), project: alpha))))
        XCTAssertFalse(surface.lists(wrongVersion)); XCTAssertFalse(surface.lists(wrongDigest))
        XCTAssertFalse(surface.lists(wrongProject)); XCTAssertFalse(surface.lists(attachment))

        try await h.deliver(projectPayload(revision: "6", icon: #"{"object_id":"art-1","version":"5","sha256":"\#(shaB)"}"#),
                            path: "/v1/projects/\(alpha.selector)?view=info")
        XCTAssertFalse(surface.lists(exact))
        let updated = try SummaryReadHarness.iconFile(project: alpha, object: "art-1", version: "5", digest: shaB)
        XCTAssertTrue(surface.lists(updated))

        try await h.deliver(projectPayload(revision: "7", icon: #"{"object_id":"art-1","version":"5","sha256":"bad"}"#),
                            path: "/v1/projects/\(alpha.selector)?view=info")
        XCTAssertFalse(surface.lists(updated))

        try await h.deliver(projectPayload(revision: "8", icon: #"{"object_id":"art-1","version":"4","sha256":"\#(shaA)"}"#),
                            path: "/v1/projects/\(alpha.selector)?view=info")
        surface.scope(to: [beta])
        XCTAssertTrue(surface.projects.isEmpty); XCTAssertFalse(surface.lists(exact)); XCTAssertTrue(desk.kept.isEmpty)
    }

    func testSettingsHandoffRevalidatesAndRefusesPolicyMutationsAndForgedSheets() async throws {
        let desk = SpySummaryDesk()
        let surface = ProjectInfoSurface(project: alpha, desk: desk)
        await surface.prepare()
        let h = SummaryReadHarness(surface: surface)

        await h.refuse("native_sheet", ["sheet": "project_settings", "project_id": "alpha"])
        try await h.deliver(projectPayload(), path: "/v1/projects/\(alpha.selector)?view=info")
        try await h.ask("open_project", ["project_id": "alpha"])
        try await h.ask("native_sheet", ["sheet": "project_settings", "project_id": "alpha"])
        await h.refuse("native_sheet", ["sheet": "project_rule", "project_id": "alpha"])
        XCTAssertEqual(desk.openedProjects, [PageID("alpha")])
        XCTAssertEqual(desk.openedSettings, [PageID("alpha")])
        desk.allowProject = false
        await h.refuse("open_project", ["project_id": "alpha"])
        desk.allowProject = true

        desk.allowSettings = false
        do { _ = try await h.ask("native_sheet", ["sheet": "project_settings", "project_id": "alpha"]); XCTFail("Opened rejected settings") } catch {}
        desk.allowSettings = true
        desk.beforeValidate = { [weak surface] in surface?.scope(to: []) }
        do { _ = try await h.ask("native_sheet", ["sheet": "project_settings", "project_id": "alpha"]); XCTFail("Opened revoked settings") } catch {}
        XCTAssertEqual(desk.openedSettings.count, 1)

        let freshDesk = SpySummaryDesk(), fresh = ProjectInfoSurface(project: alpha, desk: freshDesk)
        await fresh.prepare()
        let fh = SummaryReadHarness(surface: fresh)
        try await fh.deliver(projectPayload(), path: "/v1/projects/\(alpha.selector)?view=info")
        for (kind, fields) in [
            ("native_sheet", ["sheet": "project_rule", "project_id": "alpha"]),
            ("native_sheet", ["sheet": "agent_rule_changes", "project_id": "alpha"]),
            ("native_sheet", ["sheet": "forged_admin", "project_id": "alpha"]),
            ("native_sheet", ["sheet": "project_settings", "project_id": "beta"]),
            ("open_project", ["project_id": "beta"]), ("policy_apply", ["project_id": "alpha"]),
            ("project_settings_save", ["project_id": "alpha"]), ("agent_rule_changes", ["project_id": "alpha"]),
        ] {
            do { _ = try await fh.ask(kind, fields); XCTFail("Allowed \(kind) \(fields)") } catch {}
        }

        let rawPlace = try SummaryReadHarness.projectedValue(
            #"{"project":"alpha","details_open":true,"policy":"mutated","search":"secret"}"#,
            fields: ["project", "details_open", "policy", "search"], projects: [alpha]
        )
        XCTAssertEqual(fresh.kept(of: rawPlace), #"{"details_open":true,"project":"alpha"}"#)
        XCTAssertEqual(fresh.classes(of: PageChange(kind: "updated", family: "policy", project: PageID("alpha"))), ["policy"])
        XCTAssertEqual(fresh.classes(of: PageChange(kind: "updated", family: "ticket", project: PageID("alpha"))), [])
    }

    func testProjectedRepliesKeepOnlyKnownFieldsAndProjectScope() throws {
        let json = #"{"project_id":"beta"}"#
        XCTAssertThrowsError(try SummaryReadHarness.projectedValue(json, fields: ["project_id"], projects: [alpha]))
        XCTAssertThrowsError(try SummaryReadHarness.projectedValue("{}", fields: [], projects: []))
        let known = try SummaryReadHarness.projectedValue(#"{"extra":1,"id":"a"}"#, fields: ["id"], projects: [alpha])
        XCTAssertEqual(known.names, ["id"])
    }

    func testModuleAndTestBoundariesHaveZeroForbiddenImportsOrClientWords() async throws {
        let testsDir = URL(filePath: #filePath).deletingLastPathComponent()
        let root = testsDir.deletingLastPathComponent().deletingLastPathComponent()
        let prodFiles = try FileManager.default.contentsOfDirectory(at: root.appending(path: "Sources/ChecklistWorkspaceSummary"), includingPropertiesForKeys: nil).filter { $0.pathExtension == "swift" }
        let testFiles = try FileManager.default.contentsOfDirectory(at: testsDir, includingPropertiesForKeys: nil).filter { $0.pathExtension == "swift" }
        XCTAssertFalse(prodFiles.isEmpty)
        let prodAllowed: Set<String> = ["ChecklistSharedWeb", "Foundation"]
        let testAllowed: Set<String> = ["ChecklistSharedWeb", "ChecklistWorkspaceSummary", "Foundation", "XCTest"]
        let forbiddenWords: Set<String> = [
            "ChecklistClient", "OwnerAction", "OwnerCommandJournal", "submit", "sign",
            "WKWebView", "URLSession", "NSPasteboard", "NSWorkspace", "SharedPage", "DesktopEvents", "MediaPage",
        ]
        for file in prodFiles {
            let text = try String(contentsOf: file, encoding: .utf8)
            XCTAssertFalse(text.contains("@testable") || text.contains("@_exported"), file.lastPathComponent)
            for match in text.matches(of: /(?m)^\s*import\s+([A-Za-z_][A-Za-z0-9_]*)/) {
                XCTAssertTrue(prodAllowed.contains(String(match.output.1)), "\(file.lastPathComponent): \(match.output.1)")
            }
            let words = Set(text.matches(of: /[A-Za-z_][A-Za-z0-9_]*/).map { String($0.output) })
            XCTAssertTrue(words.isDisjoint(with: forbiddenWords), file.lastPathComponent)
        }
        for file in testFiles {
            let text = try String(contentsOf: file, encoding: .utf8)
            for match in text.matches(of: /(?m)^\s*(?:@testable\s+)?import\s+([A-Za-z_][A-Za-z0-9_]*)/) {
                XCTAssertTrue(testAllowed.contains(String(match.output.1)), "\(file.lastPathComponent): \(match.output.1)")
            }
        }
    }
}
