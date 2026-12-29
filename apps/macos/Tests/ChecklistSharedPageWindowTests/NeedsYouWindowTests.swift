import ChecklistTestFixtures
import ChecklistTestViews
import SwiftUI
import WebKit
import XCTest
@testable import ChecklistApp
@testable import ChecklistNeedsYou
@testable import ChecklistNeedsYouPlace
@testable import ChecklistSharedWeb
@testable import ChecklistTransport

extension SharedPageWindowTests {
    @MainActor
    func needsYou(_ network: NeedsYouNetwork, pin: String? = nil, open: @escaping (String) -> Void = { _ in }, _ test: (ReviewWindow, OwnerFixture) async throws -> Void) async throws {
        let bundle = try builtPage(), digest = try Data(contentsOf: bundle.root.appendingPathComponent("asset-manifest.json")).sha256
        let package = WebPackage(root: bundle.root, digest: pin ?? digest), size = CGSize(width: 1100, height: 900)
        try await paired({ network.respond($0, $1, $2) }, package: package, size: size, content: { state, runtime in
            if state.watcher.available, let client = state.watcher.client {
                NeedsYouPlace(watcher: state.watcher, inbox: state.inbox, host: (client, state.needsYou, runtime.connection.desktopEvents),
                              links: .init(storage: { _ in }, ticket: { open("ticket " + $0.id) }, project: { open("project " + $0) }))
                    .modifier(WorkspaceInboxReads(watcher: state.watcher, inbox: state.inbox, visit: state.needsYou, open: true))
            }
        }) { window, fixture in
            try await window.wait("both projects") { window.state.watcher.projects.value?.count == 2 }
            try await test(window, fixture)
            XCTAssertEqual(fixture.server.requests.map(\.path).filter { $0.hasPrefix("/v1/commands/") }, network.sent.values, "Looking at requests sends nothing")
        }
    }

    var alert: RequestTarget { RequestTarget(project: "q".opaqueID, request: "request-1".opaqueID) }

    @MainActor
    func testNeedsYouOpensTheSharedPageAndReadsOnlyABadgeBesideIt() async throws {
        try await needsYou(NeedsYouNetwork(["p", "q"])) { window, fixture in
            try await window.wait("the shared list") {
                try await window.holds("document.body.innerText.includes('Question of p') && document.body.innerText.includes('Question of q')")
            }
            XCTAssertEqual(window.page?.accessibilityLabel(), "Needs You")
            try await window.wait("the badge") { window.state.inbox.count == 2 }
            let reads = fixture.requests("/v1/workspace")
            XCTAssertFalse(reads.isEmpty)
            XCTAssertTrue(reads.allSatisfy { $0.query?.contains("limit=1") == true })
            window.state.needsYou.follow(alert)
            try await window.wait("the trusted form") { !fixture.requests("/v1/projects/q/requests/request-1").isEmpty }
            XCTAssertNil(window.state.needsYou.preference.reason)
        }
    }

    @MainActor
    func testDamagedFilesExplainTheFailureAndRetainTheAlertForRetry() async throws {
        try await needsYou(NeedsYouNetwork(["p", "q"]), pin: "damaged") { window, fixture in
            let visit = window.state.needsYou
            try await window.wait("the damaged page") { visit.preference.reason != nil && window.page == nil }
            visit.follow(alert)
            try await window.wait("the requested target") { visit.open == alert }
            XCTAssertEqual(visit.preference.reason, DesktopFailure.assets.rawValue)
            visit.preference.retry()
            try await window.wait("the second failure") { visit.preference.reason != nil && window.page == nil }
            XCTAssertEqual(visit.open, alert)
            XCTAssertTrue(fixture.requests("/v1/projects/q/requests/request-1").isEmpty)
        }
    }

    /// The count opens the only open request, and an alert of a project that this window may not read says no name.
    @MainActor
    func testTheCountAndAForeignAlertInTheOpenWindow() async throws {
        let network = NeedsYouNetwork(["q"])
        try await needsYou(network) { window, _ in
            let visit = window.state.needsYou
            visit.arrive()
            try await window.wait("the only request") { visit.open == alert }
            visit.follow(RequestTarget(project: "secret".opaqueID, request: "request-1".opaqueID))
            try await window.wait("the refusal") { visit.notice == "This request is no longer available." }
            XCTAssertEqual(visit.open, alert)
            visit.follow(nil)
            try await window.wait("the older alert") { visit.notice == "Open the request from the list." }
        }
    }

    /// The page draws the ticket alone, but it reads the whole answer or nothing. So the app may leave out no part of the Triage that the page needs.
    @MainActor
    func testATicketOfTheOwnerInATriageStandsInYourTickets() async throws {
        var opened: [String] = []
        try await needsYou(NeedsYouNetwork(["p"]), open: { opened.append($0) }) { window, _ in
            let segment = "document.querySelector(\"[data-key='segment:tickets']\")"
            try await window.wait("the count") { try await window.holds("\(segment)?.innerText.includes('1')") }
            try await window.run("\(segment).click()")
            try await window.wait("the ticket") { try await window.holds("document.querySelector('.ask-rows')?.innerText.includes('Hang the new lamp')") }
            // The app shows this button only for a ticket that an answer named.
            try await window.run("void __checklistHost.request('open_ticket', {project_id: 'p', task_id: 'lamp'})")
            let view = try HostedView(of: window.window)
            try await view.press("Open the ticket")
            try await view.wait("the ticket of the owner") { opened == ["ticket lamp"] }
        }
    }

    /// After a process failure the same request and its saved text return on Retry.
    @MainActor
    func testTheRealPageWritesIntoTheDeskAndTheStripShowsTheRequest() async throws {
        try await needsYou(NeedsYouNetwork(["p", "q"])) { window, fixture in
            let visit = window.state.needsYou, field = "document.querySelector(\"[data-key='field:notes:text']\")"
            visit.follow(alert)
            try await window.wait("the form") { try await window.holds("\(field) && !\(field).readOnly") }
            let desk = RequestDesk.of(fixture.client, alert)
            XCTAssertNotNil(desk.formRevision, "The strip stands on the read of the app")
            _ = try await window.page?.evaluateJavaScript("""
                \(field).focus();
                for (const key of "Night") document.execCommand("insertText", false, key); // The field refuses a script that only sets its value.
                true
                """)
            try await window.wait("the text in the desk") { desk.projection.fields["notes".opaqueID]?.value.string == "Night" }
            XCTAssertFalse(desk.projection.conflict, "Keys of one page are one text")
            try await desk.flush()
            try await window.wait("the mark for saved text") { try await window.holds("\(field).value === 'Night' && document.querySelector('.ask-safety').dataset.state === 'saved'") }
            let page = try XCTUnwrap(window.page)
            page.navigationDelegate?.webViewWebContentProcessDidTerminate?(page)
            try await window.wait("the recovery view") { visit.preference.reason != nil && window.page == nil }
            XCTAssertEqual(visit.preference.reason, DesktopFailure.terminated.rawValue)
            XCTAssertEqual(visit.open, alert)
            visit.preference.retry()
            try await window.wait("the restored draft") {
                try await window.holds("\(field) && !\(field).readOnly && \(field).value === 'Night'")
            }
            XCTAssertEqual(desk.projection.fields["notes".opaqueID]?.value.string, "Night")
            XCTAssertNil(visit.preference.reason)
        }
    }
}
