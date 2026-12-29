import WebKit
import XCTest
@testable import ChecklistApp
@testable import ChecklistSharedWeb
@testable import ChecklistTransport

/// What the owner sees of the compass.
private struct Compass: Equatable {
    var title, chosen, current, pill, notices: String
    var groups, takes: [String]
    var places: [String: Double]

    @MainActor init(_ window: ReviewWindow) async throws {
        let read = try await window.page?.evaluateJavaScript("""
            (() => {
              const all = where => [...document.querySelectorAll(where)], words = where => all(where).map(node => node.textContent).join("; ");
              const pick = document.querySelector("[data-key='round:group']");
              return [[words(".hub h2"), pick.selectedOptions[0]?.textContent ?? "", document.querySelector(".cell-press[aria-pressed=true]")?.dataset.item ?? "",
                  words(".pill[aria-pressed=true]"), words(".notice p")], [...pick.options].map(one => one.textContent),
                all(".cell-press").map(node => node.dataset.item + (node.closest(".dim") ? " dim" : "")),
                Object.fromEntries(all(".cell[data-place]").map(cell => [cell.dataset.place, cell.getBoundingClientRect().top]))];
            })()
            """) as? [Any]
        let words = try XCTUnwrap(read?.first as? [String])
        (title, chosen, current, pill, notices) = (words[0], words[1], words[2], words[3], words[4])
        (groups, takes) = (try XCTUnwrap(read?[1] as? [String]), try XCTUnwrap(read?[2] as? [String]))
        places = try XCTUnwrap(read?[3] as? [String: Double])
    }

    func assertStands(_ other: Self, line: UInt = #line) {
        var (mine, theirs) = (self, other)
        (mine.places, theirs.places) = ([:], [:])
        XCTAssertEqual(mine, theirs, line: line)
        XCTAssertEqual(places.count, 8, line: line)
        for (direction, place) in places { XCTAssertEqual(place, other.places[direction] ?? .infinity, accuracy: 1.5, direction, line: line) }
    }
}

/// CL-896, first review: Directions, the choice of groups, and notes that are not whole.
extension SharedPageWindowTests {
    @MainActor
    private func compass(_ window: ReviewWindow, groups: Int = 3, line: UInt = #line) async throws -> Compass {
        try await window.wait("the compass", line: line) {
            try await window.holds("document.querySelector('.compass') && document.querySelector('[data-key=\"round:group\"]')?.options.length === \(groups)")
        }
        try await Task.sleep(for: .milliseconds(250))
        return try await Compass(window)
    }

    @MainActor
    private func click(_ window: ReviewWindow, _ selector: String, line: UInt = #line) async throws {
        try await window.wait(selector, line: line) { try await window.holds("document.querySelector(`\(selector)`)") }
        try await window.run("document.querySelector(`\(selector)`).click()")
    }

    /// Chooses the group of the second action in Directions, over all items of the older round.
    @MainActor
    private func chooseWalk(_ window: ReviewWindow) async throws -> Compass {
        try await openLooks(window)
        // Back to all items, so that the page knows the three groups.
        try await click(window, "[data-key='filter:pending'][aria-pressed=true]")
        try await click(window, "[data-key='view:directions']")
        _ = try await compass(window)
        try await window.run("""
            (() => {
              const pick = document.querySelector("[data-key='round:group']");
              pick.value = [...pick.options].find(one => one.textContent.startsWith("Grub · Walk")).value;
              pick.dispatchEvent(new Event("change"));
            })()
            """)
        try await window.wait("the group") { try await window.holds("document.querySelector('.hub h2')?.textContent.startsWith('Grub · Walk')") }
        return try await compass(window)
    }

    @MainActor
    func testDirectionsKeepADimmedTakeItsGroupAndThePlaceInALowWindow() async throws {
        let network = try ReconnectNetwork(directions: true)
        try await review(network, size: CGSize(width: 640, height: 560)) { window, fixture in
            try await openLooks(window)
            try await window.wait("the filter") { try await window.holds("document.querySelector('.pill[aria-pressed=true]').textContent === 'Waiting9'") }
            try await click(window, ".card[data-item=i2] header")
            try await click(window, "[data-key='view:directions']")
            try await click(window, "[data-key='take:i1']")
            try await window.wait("the dimmed take") { try await window.holds("document.querySelector('.cell.dim .cell-press[data-item=i1][aria-pressed=true]')") }
            try await window.run("for (const node of [document.scrollingElement, document.querySelector('#main')]) node.scrollTop = 120")
            try await window.wait("the note") { window.note.contains(#""item":"i1""#) && window.note.contains(#""place":"#) }
            let before = try await compass(window)
            XCTAssertEqual([before.title, before.chosen, before.current, before.pill], ["Grub · Walk", "Grub · Walk", "i1", "Waiting9"])
            XCTAssertEqual(before.takes.first, "i1 dim")
            let scrolled = try await window.holds("Math.max(document.scrollingElement.scrollTop, document.querySelector('#main').scrollTop) > 60")
            XCTAssertTrue(scrolled, "The window is low enough to scroll")
            for _ in 0..<2 {
                try await drop(window, network, fixture)
                try await compass(window).assertStands(before)
            }
        }
    }

    @MainActor
    func testAllGroupsCanBeChosenAgainByTheirNewNames() async throws {
        let network = try ReconnectNetwork(directions: true)
        try await review(network) { window, fixture in
            let before = try await chooseWalk(window)
            XCTAssertEqual([before.title, before.chosen], ["Grub · Walk", "Grub · Walk"])
            XCTAssertEqual(before.groups, ["Grub · Run", "Grub · Walk", "Grub · Fly"])
            try await drop(window, network, fixture)
            try await compass(window).assertStands(before)
            try await drop(window, network, fixture) { _ = network.renamed.add("Jump") }
            var after = before
            (after.title, after.chosen, after.groups[1]) = ("Grub · Jump", "Grub · Jump", "Grub · Jump")
            try await compass(window).assertStands(after)
        }
    }

    @MainActor
    func testAGroupWithALongNameComesBackWithItsTake() async throws {
        let network = try ReconnectNetwork(directions: true)
        network.renamed.add("Walk" + String(repeating: " jump and turn", count: 580))
        try await review(network) { window, fixture in
            _ = try await chooseWalk(window)
            try await click(window, ".cell-press[data-item=i4]")
            try await window.wait("the note") { window.note.contains(#""item":"i4""#) }
            let before = try await compass(window)
            XCTAssertGreaterThan(before.title.utf8.count, 8000)
            XCTAssertEqual(before.current, "i4")
            try await drop(window, network, fixture)
            try await compass(window).assertStands(before)
        }
    }

    @MainActor
    func testAChosenGroupStaysWhenItsCurrentTakeIsGone() async throws {
        let network = try ReconnectNetwork(directions: true)
        try await review(network) { window, fixture in
            var after = try await chooseWalk(window)
            try await click(window, "[data-key='take:i1']")
            try await window.wait("the note") { window.note.contains(#""item":"i1""#) }
            try await drop(window, network, fixture) { _ = network.gone.add(1) }
            let now = try await compass(window)
            (after.takes, after.current, after.pill) = (["i2"] + (3...9).map { "i\($0)" }, "i2", "All10")
            now.assertStands(after)
        }
    }

    @MainActor
    func testANoteThatIsNotWholeNeverKeepsThePageFromOpening() async throws {
        let network = try ReconnectNetwork()
        try await review(network) { window, fixture in
            try await openLooks(window)
            try await window.wait("the note") { window.note.contains(#""round":"looks""#) && window.note.contains("pending") }
            let good = window.note, place = window.state.sharedMedia.place
            // The app ignores a note about anything else than the round on the screen, and refuses a longer one. It keeps only known names.
            let refused = try await window.page?.callAsyncJavaScript("""
                const tell = place => __checklistHost.request("place", {project_id: "p", place}).then(() => "taken", () => "refused");
                const long = length => { const whole = JSON.stringify({round: "looks", item: ""}); return JSON.stringify({round: "looks", item: "x".repeat(length - whole.length)}); };
                return [await tell('{"round":".."}'), await tell('{"round":"newer"}'), await tell("no note"), await tell(long(8001)), long(8000).length, await tell(long(8000))];
                """, contentWorld: .page) as? [AnyHashable]
            XCTAssertEqual(refused, ["taken", "taken", "taken", "refused", 8000, "taken"])
            XCTAssertEqual(window.note.utf8.count, 8000)
            _ = try await window.page?.callAsyncJavaScript("await __checklistHost.request('place', {project_id: 'p', place: note}); return true",
                                                          arguments: ["note": #"{"round":"looks","item":"i5","more":"an answer"}"#], contentWorld: .page)
            XCTAssertEqual(window.note, #"{"item":"i5","round":"looks"}"#)
            // Each note waits for the next page only when the one before is closed. An open page tells its own place.
            for note in [#"{"round":".."}"#, #"{"round":"a/b","item":"i5"}"#, "[", String(repeating: "x", count: 9000)] {
                try await drop(window, network, fixture) { place.keep(note, project: "p", client: fixture.client) }
                _ = try await window.opens("Newer")
            }
            try await drop(window, network, fixture) { place.keep(good, project: "p", client: fixture.client) }
            _ = try await window.opens("Looks")
        }
    }
}
