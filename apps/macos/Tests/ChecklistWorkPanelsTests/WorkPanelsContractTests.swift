import ChecklistNativeHandoff
import ChecklistOwner
import ChecklistTicketIntents
import ChecklistTicketPanels
import ChecklistTransport
import ChecklistWorkPanels
import ChecklistWorkReview
import Foundation
import XCTest

@MainActor
final class WorkPanelsContractTests: XCTestCase {
    private let project = TicketID("proj-demo")
    private let task = TicketID("task-1")
    private let revision = TicketID("5")

    private var repoMacRoot: URL {
        URL(filePath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
    }

    func testWorkFormProviderClaimsOnlyWorkReviewAndHandoffForms() throws {
        let client = ChecklistClient(origin: try ServerOrigin("https://checklist.example"))
        let provider = WorkFormProvider(client: client)
        XCTAssertEqual(provider.forms, [.workForm, .reviewForm, .handoffForm])
        let displayed = DisplayedRevision(project: project, id: task, revision: revision)

        for form in WorkEditForm.allCases {
            let intent = TicketIntent.workForm(.init(target: displayed, form: form))
            XCTAssertNotNil(provider.form(for: intent, entry: .page, close: {}), form.rawValue)
        }
        for form in ReviewEditForm.allCases {
            let intent = TicketIntent.reviewForm(.init(project: project, task: task, form: form, targetID: TicketID("t-1")))
            XCTAssertNotNil(provider.form(for: intent, entry: .page, close: {}), form.rawValue)
        }
        for form in HandoffEditForm.allCases {
            let intent = TicketIntent.handoffForm(.init(project: project, task: task, form: form))
            XCTAssertNotNil(provider.form(for: intent, entry: .page, close: {}), form.rawValue)
        }
        // Unrelated forms return nil so other providers handle them.
        XCTAssertNil(provider.form(for: .filesAdd(project: project, task: task), entry: .page, close: {}))
        XCTAssertNil(provider.form(for: .newTicket(project: project, epic: nil), entry: .page, close: {}))
    }

    func testWorkCasesFixtureMatchesNativeCommandsAndLimitations() throws {
        let url = repoMacRoot.appending(path: "Tests/Shared/work-cases.json")
        let data = try Data(contentsOf: url)
        let fixture = try JSONDecoder().decode(WatchValue.self, from: data)
        let cases = fixture["cases"].array
        XCTAssertEqual(cases.count, 15)

        let forbidden = Set(fixture["forbidden_secret_fields"].array.compactMap(\.string))
        XCTAssertEqual(forbidden, WorkSecretGuard.forbiddenFields)

        let providers = fixture["supported_providers"].array.compactMap(\.string)
        XCTAssertEqual(providers, ContinuationProvider.allCases.map(\.rawValue))
        XCTAssertTrue(providers.contains("gemini"))

        // Row 147 & 153 limitations: no case mutates ticket requirements or records an independent verdict.
        let methods = Set(cases.compactMap { $0["method"].string })
        XCTAssertFalse(methods.contains("review_record"))
        XCTAssertFalse(methods.contains("review_draft_submit"))
        XCTAssertFalse(methods.contains("t3_start"))
        XCTAssertFalse(methods.contains("task_requirements_edit"))
        XCTAssertTrue(methods.contains("work_claim"))
        XCTAssertTrue(methods.contains("work_submit"))
        XCTAssertTrue(methods.contains("finding_waive"))
        XCTAssertTrue(methods.contains("task_complete"))
        XCTAssertTrue(methods.contains("connection_revoke"))
        XCTAssertTrue(methods.contains("connection_allow"))
    }

    func testClosurePolicyRequiresIndependentHostProofOfProcessAndRegistryAbsence() throws {
        let url = repoMacRoot.appending(path: "Tests/Shared/work-cases.json")
        let fixture = try JSONDecoder().decode(WatchValue.self, from: Data(contentsOf: url))
        for item in fixture["closure_cases"].array {
            let actual = WorkClosureStatus.classify(
                state: item["state"].string,
                errorCode: item["error_code"].string,
                missingCapability: item["missing_capability"].string,
                observationRef: item["observation_ref"].string,
                blockedOn: item["blocked_on"].string
            )
            let expected = try XCTUnwrap(item["expected"].string)
            switch (expected, actual) {
            case ("confirmed_closed", .confirmedClosed): break
            case ("release_pending", .releasePending): break
            case ("unproven", .unproven): break
            default: XCTFail("Closure mismatch for \(item["name"].string ?? "case"): expected \(expected), got \(actual)")
            }
        }
    }

    func testGeminiSupportedInContinuationAndReviewPreparationAndNoT3ControlsInWorkPanels() throws {
        XCTAssertEqual(ContinuationProvider.gemini.title, "Gemini")
        XCTAssertNil(ContinuationProvider.gemini.bundleID)
        XCTAssertEqual(WorkReviewPreparation.providerTitle("gemini"), "Gemini")
        let contract: WatchValue = .object([
            "review_policy": .object([
                "allowed_providers": .array([.string("codex"), .string("claude"), .string("gemini")]),
                "roles": .object(["reviewer": .object(["providers": .array([.string("gemini"), .string("claude")])])]),
            ]),
        ])
        XCTAssertEqual(WorkReviewPreparation.providers(in: contract), ["claude", "gemini"])

        // Verify zero WebKit/ChecklistSharedWeb/ChecklistSharedTickets imports and zero Start/Open in T3 strings.
        let dir = repoMacRoot.appending(path: "Sources/ChecklistWorkPanels")
        let files = try FileManager.default.contentsOfDirectory(at: dir, includingPropertiesForKeys: nil)
            .filter { $0.pathExtension == "swift" }
        XCTAssertFalse(files.isEmpty)
        for file in files {
            let text = try String(contentsOf: file, encoding: .utf8)
            XCTAssertFalse(text.contains("import WebKit"), file.lastPathComponent)
            XCTAssertFalse(text.contains("import ChecklistSharedWeb"), file.lastPathComponent)
            XCTAssertFalse(text.contains("import ChecklistSharedTickets"), file.lastPathComponent)
            XCTAssertFalse(text.contains("Start in T3"), file.lastPathComponent)
            XCTAssertFalse(text.contains("Open in T3"), file.lastPathComponent)
            XCTAssertFalse(text.contains("T3TicketActions"), file.lastPathComponent)
        }
    }
}
