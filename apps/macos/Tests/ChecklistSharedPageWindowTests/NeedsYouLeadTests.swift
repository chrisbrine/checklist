import ChecklistTestViews
import SwiftUI
import WebKit
import XCTest
@testable import ChecklistApp
@testable import ChecklistNeedsYou
@testable import ChecklistNeedsYouPlace
@testable import ChecklistSharedNeedsYou
@testable import ChecklistSharedWeb
@testable import ChecklistTransport

/// Where alerts, counts and VoiceOver lead in the window of the app.
extension SharedPageWindowTests {
    /// VoiceOver presses a button of the page, and the app sees no event. Without a strip the app shows the button itself.
    @MainActor
    func testVoiceOverGetsANativeButtonBesideAPageWithoutAStrip() async throws {
        var opened: [String] = []
        try await needsYou(NeedsYouNetwork(["p", "q"]), open: { opened.append($0) }) { window, _ in
            try await window.wait("the shared list") { try await window.holds("document.body.innerText.includes('Question of q')") }
            let view = try HostedView(of: window.window)
            for (kind, fields, button, wanted) in [("open_ticket", ["project_id": "q", "task_id": "t"], "Open the ticket", "ticket t"),
                                                   ("open_project", ["project_id": "q"], "Open the project", "project q")] {
                let told = try await window.page?.callAsyncJavaScript("return (await __checklistHost.request(kind, fields)).offered", arguments: ["kind": kind, "fields": fields],
                                                                      contentWorld: .page) as? String
                XCTAssertEqual(told, "native")
                XCTAssertFalse(opened.contains(wanted), "The page alone opens nothing")
                try await view.press(button)
                try await view.wait("the effect of \(button)") { opened.last == wanted }
                try await view.wait("the end of the offer") { !view.isEnabled(button) }
            }
        }
    }

    private var pressed: String { "document.querySelector('.ask-segments [aria-pressed=true]').textContent" }
    private var isList: String {
        "\(pressed).startsWith('Requests') && document.querySelector('[data-request]').dataset.request !== 'open' && document.querySelector('[data-key=search]').value === '' && document.querySelectorAll('.ask-row').length > 0"
    }

    @MainActor
    func testTheSharedListGoesToABlockerOnItsSecondPage() async throws {
        try await needsYou(NeedsYouNetwork(count: 60, blocks: [5])) { window, _ in
            window.state.needsYou.arrive()
            try await window.wait("the row") { try await window.holds(#"document.activeElement?.dataset.key === 'request:["p","request-5"]'"#) }
            let isOpen = try await window.holds("document.querySelector('[data-request]').dataset.request === 'open'")
            XCTAssertFalse(isOpen)
        }
    }

    @MainActor
    func testAnOldAlertBringsTheSharedListBackFromEveryView() async throws {
        try await needsYou(NeedsYouNetwork(["p", "q"])) { window, fixture in
            let visit = window.state.needsYou, form = "document.querySelector(\"[data-key='field:notes:text']\")"
            visit.follow(alert)
            try await window.wait("the request") { try await window.holds("\(form) && !\(form).readOnly") }
            visit.follow(nil)
            try await window.wait("the list after a request") { try await window.holds(isList) }
            XCTAssertNil(visit.open)
            try await window.run("document.querySelector('[data-key=search]').focus(); document.execCommand('insertText', false, 'no such words')")
            try await window.wait("the search") { fixture.server.requests.contains { $0.query?.contains("text=no") == true } }
            visit.follow(nil)
            try await window.wait("the list after a search") { try await window.holds(isList) }
            visit.lead(to: .tickets)
            try await window.wait("Your tickets") { try await window.holds("\(pressed).startsWith('Your tickets')") }
            visit.follow(nil)
            try await window.wait("the list after the tickets") { try await window.holds(isList) }
        }
    }

    @MainActor
    func testAnEmptyCountReturnsFromYourTicketsToOpenRequests() async throws {
        let network = NeedsYouNetwork(["p", "q"])
        try await needsYou(network) { window, _ in
            let visit = window.state.needsYou
            visit.lead(to: .tickets)
            try await window.wait("Your tickets") { try await window.holds("\(pressed).startsWith('Your tickets')") }
            network.open.add([])
            network.tickets.add(0)
            visit.arrive()
            try await window.wait("open requests") { try await window.holds("\(pressed).startsWith('Requests')") }
            XCTAssertNil(visit.open)
            XCTAssertNil(visit.notice)
        }
    }

    /// The agent sends a new form twice. The owner takes the first one on the strip, and the second one with another alert.
    @MainActor
    func testANewFormComesToPageAndStripTogether() async throws {
        let network = NeedsYouNetwork(["q"])
        try await needsYou(network) { window, fixture in
            let visit = window.state.needsYou, desk = RequestDesk.of(fixture.client, alert), form = "document.querySelector(\"[data-key='field:notes:text']\")"
            func type(_ text: String) async throws { try await window.run("\(form).focus(); document.execCommand('insertText', false, '\(text)')") }
            var written: String? { desk.projection.fields["notes".opaqueID]?.value.string }
            visit.follow(alert)
            try await window.wait("the request") { try await window.holds("\(form) && !\(form).readOnly") }
            try await type("Night")
            try await window.wait("the text") { written == "Night" }

            // The page has not read the new form yet when the owner takes it on the strip.
            network.pageReads.hold()
            _ = network.forms.add("one more")
            network.tell("form-8", project: "q")
            try await window.wait("the change on the strip") { desk.changed && network.pageReads.isAsked }
            try await type("?")
            try await Task.sleep(for: .milliseconds(200))
            XCTAssertEqual(written, "Night", "Nothing is written into the old version any more")
            try await desk.showNewVersion(revision: 12, form: 8)
            try await Task.sleep(for: .milliseconds(300))
            network.pageReads.goOn()
            try await window.wait("the page to follow the strip") { try await window.holds("document.body.innerText.includes('one more') && !\(form).readOnly && \(form).value === 'Night'") }
            try await type(" sky")
            try await window.wait("the longer text") { written == "Night sky" }

            _ = network.forms.add("and another")
            network.tell("form-9", project: "q")
            try await window.wait("the next change") { try await window.holds("\(form).readOnly && document.body.innerText.includes('one more')") && desk.changed }
            visit.follow(alert)
            try await window.wait("the strip to follow the page") { desk.formRevision == 9 && !desk.changed }
            try await window.wait("the page") { try await window.holds("document.body.innerText.includes('and another') && !\(form).readOnly && \(form).value === 'Night sky'") }
        }
    }

    /// The app still reads the request when its project goes away. Neither the strip nor a draft may come after that.
    @MainActor
    func testAProjectThatLeavesDuringTheFirstReadLeavesTheOtherUsable() async throws {
        let network = NeedsYouNetwork(["p", "q"])
        try await needsYou(network) { window, fixture in
            let visit = window.state.needsYou, view = try HostedView(of: window.window), form = "document.querySelector(\"[data-key='field:notes:text']\")"
            try await window.wait("the shared list") { try await window.holds("document.body.innerText.includes('Question of q')") }
            network.reads.hold()
            visit.follow(alert)
            try await window.wait("the read of the app") { network.reads.isAsked }
            network.revoke("q")
            try await window.wait("the page without the project") { try await window.holds("document.body.innerText.includes('Question of p') && !document.body.innerText.includes('Question of q')") }
            network.reads.goOn()
            try await Task.sleep(for: .milliseconds(300))
            XCTAssertFalse(view.shows("Send answer"), "The strip of a project that is gone")
            visit.follow(RequestTarget(project: "p".opaqueID, request: "request-1".opaqueID))
            try await window.wait("the other project") { try await window.holds("\(form) && !\(form).readOnly") }
            XCTAssertNotNil(RequestDesk.of(fixture.client, RequestTarget(project: "p".opaqueID, request: "request-1".opaqueID)).formRevision)
        }
    }
}
