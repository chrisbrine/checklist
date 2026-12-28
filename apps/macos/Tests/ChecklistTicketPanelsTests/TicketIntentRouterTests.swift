import ChecklistTicketIntents
import ChecklistTicketPanels
import SwiftUI
import XCTest

@MainActor
private final class StubProvider: TicketFormProvider {
    let forms: Set<TicketFormKind>
    let buildsView: Bool

    init(forms: Set<TicketFormKind>, buildsView: Bool) {
        self.forms = forms
        self.buildsView = buildsView
    }

    func form(for intent: TicketIntent, entry: FormEntry, close: @escaping () -> Void) -> AnyView? {
        buildsView ? AnyView(Text("Form \(entry.rawValue)")) : nil
    }
}

@MainActor
final class TicketIntentRouterTests: XCTestCase {
    private let sampleTarget = DisplayedRevision(project: TicketID("p"), id: TicketID("t1"), revision: TicketID("3"))
    private let sampleMenu = RowMenuIntent(
        project: TicketID("p"), task: TicketID("t1"), key: TicketID("CL-12"),
        anchor: TicketAnchor(x: 20, y: 40, width: 32, height: 24)
    )

    func testFallbackNoticeShownWhenProviderReturnsNil() {
        let router = TicketIntentRouter(providers: [StubProvider(forms: [.ticketForm], buildsView: false)])
        let accepted = router.receive(.ticketForm(.init(target: sampleTarget, form: .archive)))
        XCTAssertTrue(accepted)
        XCTAssertNil(router.activeForm)
        XCTAssertEqual(router.notice, TicketIntentRouter.fallbackNotice)
    }

    func testSecondModalRequestIsRefusedWhileAFormIsOpen() {
        let router = TicketIntentRouter(providers: [StubProvider(forms: [.ticketForm, .ticketChange], buildsView: true)])
        XCTAssertTrue(router.receive(.ticketForm(.init(target: sampleTarget, form: .title))))
        XCTAssertTrue(router.isPresentingControl)
        XCTAssertFalse(router.receive(.ticketChange(.init(target: sampleTarget, what: .status,
                                                          anchor: TicketAnchor(x: 0, y: 0, width: 10, height: 10)))))
        XCTAssertFalse(router.receive(.rowMenu(sampleMenu)))
        router.dismissForm()
        XCTAssertFalse(router.isPresentingControl)
    }

    func testRowMenuIgnoresChoiceWithin400MsAndNeverWritesPasteboardOnOpen() {
        let now: TimeInterval = 100.0
        var copied: [String] = []
        var opened: [(TicketID, TicketID)] = []
        var actions = TicketRouterActions()
        actions.copyText = { copied.append($0) }
        actions.openTicketFromMenu = { opened.append(($0, $1)) }
        let router = TicketIntentRouter(actions: actions, clock: { now })

        // First request opens menu; 99 more while open are refused.
        XCTAssertTrue(router.receive(.rowMenu(sampleMenu)))
        for _ in 0..<99 {
            XCTAssertFalse(router.receive(.rowMenu(sampleMenu)))
        }
        XCTAssertEqual(copied, [], "Opening row menu must never write to pasteboard")
        XCTAssertEqual(opened.count, 0)

        // Choice at 399 ms is ignored.
        XCTAssertFalse(router.chooseRowMenu(.copyKey, at: 100.399))
        XCTAssertEqual(copied, [])
        XCTAssertNotNil(router.activeRowMenu)

        // Choice at 400 ms succeeds and closes menu.
        XCTAssertTrue(router.chooseRowMenu(.copyKey, at: 100.400))
        XCTAssertEqual(copied, ["CL-12"])
        XCTAssertNil(router.activeRowMenu)
    }

    func testPreviewNeedsSettledNativeChoiceAndBlocksAnotherForm() {
        var actions = TicketRouterActions()
        var previews: [RowMenuIntent] = []
        actions.rowSheet = { menu, action in
            XCTAssertEqual(action, .preview)
            previews.append(menu)
            return AnyView(EmptyView())
        }
        let router = TicketIntentRouter(actions: actions, clock: { 100 })
        XCTAssertTrue(router.receive(.rowMenu(sampleMenu)))
        XCTAssertFalse(router.chooseRowMenu(.preview, at: 100.399))
        XCTAssertTrue(previews.isEmpty)
        XCTAssertTrue(router.chooseRowMenu(.preview, at: 100.400))
        XCTAssertEqual(previews, [sampleMenu])
        XCTAssertNil(router.activeRowMenu)
        XCTAssertTrue(router.isPresentingControl)
        XCTAssertFalse(router.receive(.rowMenu(sampleMenu)))
        router.dismissForm()
        XCTAssertFalse(router.isPresentingControl)
    }

    func testPanelPlacementClampsHostileAnchorInsidePageBounds() {
        let bounds = CGSize(width: 800, height: 600)
        let panel = CGSize(width: 260, height: 220)
        let huge = TicketPanelPlacement.clamped(anchor: TicketAnchor(x: 9_999, y: 9_999, width: 100, height: 100),
                                                panelSize: panel, pageBounds: bounds)
        XCTAssertLessThanOrEqual(huge.x + panel.width, bounds.width)
        XCTAssertLessThanOrEqual(huge.y + panel.height, bounds.height)

        let negative = TicketPanelPlacement.clamped(anchor: TicketAnchor(x: -500, y: -500, width: 0, height: 0),
                                                    panelSize: panel, pageBounds: bounds)
        XCTAssertGreaterThanOrEqual(negative.x, 8)
        XCTAssertGreaterThanOrEqual(negative.y, 8)
    }
}
