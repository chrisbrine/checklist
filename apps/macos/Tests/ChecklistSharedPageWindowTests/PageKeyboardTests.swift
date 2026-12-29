import AppKit
import ChecklistTestFixtures
import ChecklistTestViews
import SwiftUI
import WebKit
import XCTest
@testable import ChecklistApp
@testable import ChecklistSharedWeb
@testable import ChecklistTransport
@testable import ChecklistTrustedControls

/// CL-1023: a shared page never takes the keyboard from a field or a chosen button of the app. Real page, real strip, real events.
extension SharedPageWindowTests {
    private static let title = ".card[aria-current=true] .quick-title"
    private static let place = "document.activeElement?.dataset?.key ?? document.activeElement?.localName"

    /// The older round in Cards, with the strip of its first take below.
    @MainActor
    private func beside(_ network: ReconnectNetwork, _ test: (Keyboard, NSTextField) async throws -> Void) async throws {
        try await review(network) { window, fixture in
            fixture.device.permit(20)
            try await openLooks(window)
            try await window.settles()
            let keyboard = Keyboard(window: window)
            try await window.wait("the note field of the strip") { keyboard.field != nil }
            try await test(keyboard, try XCTUnwrap(keyboard.field))
        }
    }

    /// An agent accepts a take. The page reads the round again and draws it.
    @MainActor
    private func change(_ item: Int, _ network: ReconnectNetwork, _ keyboard: Keyboard) async throws {
        let count = "document.querySelector('.pill[aria-pressed=true]').textContent", before = try await keyboard.text(count)
        _ = network.accepted.add(item)
        network.streams.values.last?.write(ActivityFrame.change("c\(item)", cursor: "c\(item)", project: "p", entity: .init(id: "i\(item)", kind: "media_item", revision: 12),
                                                                kind: "media.item.changed"))
        try await keyboard.window.wait("the new count") { try await keyboard.text(count) != before }
        try await Task.sleep(for: .milliseconds(500))
    }

    /// What the owner types stays in the note, also a letter that is a key of the page.
    @MainActor
    private func assertTyping(_ keyboard: Keyboard, after what: String, line: UInt = #line) async throws {
        XCTAssertEqual(keyboard.holder, .field, what, line: line)
        let before = keyboard.field?.stringValue ?? ""
        try await keyboard.type("v")
        XCTAssertEqual(keyboard.field?.stringValue, before + "v", what, line: line)
        let isCards = try await keyboard.window.holds("document.querySelector('.card')")
        XCTAssertTrue(isCards, "The letter changed the view, \(what)", line: line)
    }

    @MainActor
    func testANoteKeepsTheKeyboardAtALiveChange() async throws {
        let network = try ReconnectNetwork(hasStrip: true)
        try await beside(network) { keyboard, note in
            try await keyboard.press(Self.title)
            try await keyboard.window.run("document.querySelector('.media-summary').hidePopover()")
            try keyboard.begin(note)
            try await keyboard.type("n")
            try await change(79, network, keyboard)
            try await assertTyping(keyboard, after: "a live change, Quick details closed")
            try await keyboard.press(Self.title)
            try keyboard.begin(try XCTUnwrap(keyboard.field))
            try await change(78, network, keyboard)
            try await assertTyping(keyboard, after: "a live change, Quick details open")
        }
    }

    @MainActor
    func testANoteKeepsTheKeyboardWhenThePageClosesSomething() async throws {
        try await beside(ReconnectNetwork(hasStrip: true)) { keyboard, note in
            try await keyboard.press(Self.title)
            try keyboard.begin(note)
            try await keyboard.scroll(900)
            let isClosed = try await keyboard.window.holds("!document.querySelector(':popover-open')")
            XCTAssertTrue(isClosed, "The owner has scrolled on")
            try await assertTyping(keyboard, after: "the page closed Quick details")
            for script in ["const o = document.querySelector('[data-key=\"round:options\"]'); o.focus(); o.click(); document.querySelector(':popover-open').hidePopover()",
                           "document.querySelector('.card h2').focus()", "window.focus()"] {
                try await keyboard.window.run("(() => { \(script) })()")
                try await Task.sleep(for: .milliseconds(300))
                try await assertTyping(keyboard, after: script)
            }
        }
    }

    /// The place in the page moves on with what the page does, so the owner finds it when they come back. The note has words, so it keeps its take.
    @MainActor
    func testTheOwnerComesBackToASensiblePlace() async throws {
        let network = try ReconnectNetwork(hasStrip: true)
        try await beside(network) { keyboard, note in
            try await keyboard.press(Self.title)
            try keyboard.begin(note)
            try await keyboard.type("n")
            try await keyboard.scroll(900)
            let isHeading = try await keyboard.window.holds("document.activeElement.matches('.card h2') && document.activeElement.closest('.card').getBoundingClientRect().bottom > 160")
            XCTAssertTrue(isHeading, "The heading of a take on the screen")
            let place = try await keyboard.text(Self.place)
            try await change(79, network, keyboard)
            let same = try await keyboard.text(Self.place)
            XCTAssertEqual(same, place, "Also after a drawing")
            XCTAssertEqual(keyboard.holder, .field)
            let page = try XCTUnwrap(keyboard.window.page)
            try await keyboard.click(page, at: CGPoint(x: page.bounds.maxX - 12, y: page.bounds.midY))
            XCTAssertEqual(keyboard.holder, .page, "A click leads into the page")
            try await keyboard.type("v")
            let isOther = try await keyboard.window.holds("!document.querySelector('.card')")
            XCTAssertTrue(isOther, "The keys of the page work again")
        }
    }

    /// A button that the owner has chosen stays chosen. A strip that rests on its title leaves the keyboard to the page, as before.
    @MainActor
    func testAChosenButtonKeepsTheKeyboardAndARestingStripDoesNot() async throws {
        let network = try ReconnectNetwork(hasStrip: true)
        try await beside(network) { keyboard, _ in
            try await keyboard.press(Self.title)
            try await keyboard.window.run("document.querySelector('.media-summary').hidePopover()")
            let buttons = keyboard.views(DecisionButton.self), button = try XCTUnwrap(buttons.first { $0.key != "title" }), rest = try XCTUnwrap(buttons.first { $0.key == "title" })
            XCTAssertTrue(keyboard.window.window.makeFirstResponder(button))
            try await change(79, network, keyboard)
            XCTAssertEqual(keyboard.holder, .button(button.key))
            XCTAssertTrue(keyboard.window.window.makeFirstResponder(rest))
            try await keyboard.window.run("document.querySelector('[data-key=\"round:options\"]').focus()")
            try await Task.sleep(for: .milliseconds(300))
            XCTAssertEqual(keyboard.holder, .page)
        }
    }

    /// The page chooses another take, or goes and comes back with the connection. Each time a new strip appears, and it takes the keyboard from no field.
    @MainActor
    func testAnotherFieldKeepsTheKeyboardWhenANewStripAppears() async throws {
        let network = try ReconnectNetwork(hasStrip: true)
        try await review(network) { window, fixture in
            try await openLooks(window)
            let keyboard = Keyboard(window: window), field = NSTextField(frame: .init(x: 5, y: 5, width: 200, height: 24))
            window.window.contentView?.addSubview(field)
            let strip = { keyboard.views(DecisionButton.self).first { $0.key == "title" }?.title }, before = strip()
            try keyboard.begin(field)
            try await keyboard.scroll(900)
            try await window.wait("the strip of the next take") { strip() != nil && strip() != before }
            XCTAssertEqual(keyboard.holder, .field)
            try await drop(window, network, fixture)
            _ = try await window.opens("Looks")
            try await window.settles()
            try await window.wait("the strip after the reconnect") { strip() != nil }
            try await window.run("document.querySelector('.card h2').focus()")
            try await Task.sleep(for: .milliseconds(300))
            XCTAssertEqual(keyboard.holder, .field)
            try await keyboard.type("v")
            XCTAssertEqual(field.stringValue, "v")
        }
    }

    /// The window of the app with its sidebar. Needs You is not open yet.
    @MainActor
    private func withSidebar(_ test: (Keyboard, NSTableView) async throws -> Void) async throws {
        let network = NeedsYouNetwork(["p", "q"]), bundle = try builtPage()
        let package = WebPackage(root: bundle.root, digest: try Data(contentsOf: bundle.root.appendingPathComponent("asset-manifest.json")).sha256)
        try await paired({ network.respond($0, $1, $2) }, package: package, size: CGSize(width: 1300, height: 900), content: { state, runtime in
            @Bindable var state = state
            ChecklistWorkspace(watcher: state.watcher, inbox: state.inbox, globalInboxCount: 2, connectionLabel: runtime.connection.status, destination: $state.destination,
                               mediaProject: $state.mediaProject, actions: .init(capture: {}, newProject: {}, projectSettings: {}, openStorage: { _ in }))
        }) { window, _ in
            let keyboard = Keyboard(window: window)
            try await window.wait("the sidebar") { (keyboard.views(NSTableView.self).first?.numberOfRows ?? 0) > 4 }
            try await test(keyboard, try XCTUnwrap(keyboard.views(NSTableView.self).first))
        }
    }

    /// The owner clicks on Needs You in the sidebar.
    @MainActor
    private func openNeedsYou(_ keyboard: Keyboard, _ list: NSTableView) async throws {
        let row = list.rect(ofRow: 2)
        XCTAssertEqual(keyboard.holder, .other)
        try await keyboard.click(list, at: CGPoint(x: row.minX + 60, y: row.midY))
        XCTAssertEqual(keyboard.window.state.destination, .needsYou)
        try await keyboard.window.wait("the shared list") { try await keyboard.window.holds("document.querySelectorAll('.ask-row').length === 2") }
    }

    @MainActor
    private func assertKeysWork(_ keyboard: Keyboard, line: UInt = #line) async throws {
        XCTAssertEqual(keyboard.holder, .page, "The page sets its focus when it opens", line: line)
        try await keyboard.type("?")
        let isOpen = try await keyboard.window.holds("document.querySelector('dialog[open]')")
        XCTAssertTrue(isOpen, "The keys of the page work", line: line)
    }

    /// At the start SwiftUI gives the keyboard to something in the sidebar, and a click beside the rows gives it to their list. A row that opens a page leaves it
    /// there. Nobody uses it there, so the page takes it.
    @MainActor
    func testAPageThatTheSidebarOpensGetsTheKeys() async throws {
        try await withSidebar { keyboard, list in
            try await openNeedsYou(keyboard, list)
            try await assertKeysWork(keyboard)
            let first = keyboard.window.page
            keyboard.window.state.destination = .agents
            try await keyboard.window.wait("another page") { keyboard.window.page !== first }
            XCTAssertTrue(keyboard.window.window.makeFirstResponder(list))
            try await openNeedsYou(keyboard, list)
            try await assertKeysWork(keyboard)
        }
    }

    @MainActor
    func testWhatTheOwnerReachedWithTabKeepsTheKeyboard() async throws {
        try await withSidebar { keyboard, list in
            try await openNeedsYou(keyboard, list)
            try keyboard.tab(to: list)
            try await keyboard.window.run("document.activeElement?.blur(); document.querySelector('.ask-row').focus()")
            try await Task.sleep(for: .milliseconds(300))
            XCTAssertTrue(keyboard.window.window.firstResponder === list)
        }
    }

    /// Find, Back, the next request and the way to a question are orders of the owner, so they lead from the answer into the page. What the app tells the page by
    /// itself does not.
    @MainActor
    func testAnOrderOfTheOwnerLeadsIntoThePage() async throws {
        try await needsYou(NeedsYouNetwork(["p", "q"], isShort: true)) { window, _ in
            window.state.needsYou.follow(alert)
            let keyboard = Keyboard(window: window), commands = PageCommands(hasSearch: true)
            try await window.wait("the field of the answer") { keyboard.field != nil }
            try await Task.sleep(for: .milliseconds(500))
            commands.page = window.page
            commands.opened()
            @MainActor func check(_ what: String, _ holder: Keyboard.Holder, _ order: @MainActor () -> Void) async throws {
                try await window.wait("the field before \(what)") { keyboard.field != nil }
                try keyboard.begin(try XCTUnwrap(keyboard.field))
                order()
                try await Task.sleep(for: .milliseconds(500))
                XCTAssertEqual(keyboard.holder, holder, what)
            }
            try await check("refresh", .field) { commands.ask(.refresh) }
            try await check("the draft", .field) { commands.ask(.draft) }
            try await check("a question", .page) { commands.ask(.showField, "\"notes\"") }
            try await check("Find", .page, commands.find)
            let isSearch = try await window.holds("document.activeElement.matches('.ask-search')")
            XCTAssertTrue(isSearch, "The next letters are the search")
            try await check("the request before", .page) { commands.ask(.move, "-1") }
            try await check("Back", .page, commands.back)
        }
    }

    /// The same class draws every shared page. Here the answer to a request stands beside Needs You.
    @MainActor
    func testAnAnswerKeepsTheKeyboardBesideNeedsYou() async throws {
        let network = NeedsYouNetwork(["p", "q"], isShort: true)
        try await needsYou(network) { window, _ in
            window.state.needsYou.follow(alert)
            let keyboard = Keyboard(window: window)
            try await window.wait("the field of the answer") { keyboard.field != nil }
            try await Task.sleep(for: .milliseconds(500))
            try keyboard.begin(try XCTUnwrap(keyboard.field))
            try await keyboard.type("n")
            let focus = "(() => { const all = [...document.querySelectorAll('button, h1, h2, [tabindex]')].filter(node => node.checkVisibility()); all.at(-1).focus(); return all.length; })()"
            let count = try await window.page?.evaluateJavaScript(focus) as? Int
            XCTAssertGreaterThan(count ?? 0, 0)
            try await Task.sleep(for: .milliseconds(300))
            XCTAssertEqual(keyboard.holder, .field)
            network.tell("again", project: "q")
            try await Task.sleep(for: .milliseconds(900))
            XCTAssertEqual(keyboard.holder, .field)
            try await keyboard.type("v")
            XCTAssertEqual(keyboard.field?.stringValue, "nv")
        }
    }
}
