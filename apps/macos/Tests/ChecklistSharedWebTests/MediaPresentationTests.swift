@testable import ChecklistMediaTestFixtures
import ChecklistStyle
import ChecklistTransport
import XCTest
@testable import ChecklistSharedWeb

final class MediaPresentationTests: XCTestCase {
    private let options: [String: [String: MediaRoundSheet]] = [
        "draft": ["new_item": .item, "intake": .intake, "publish": .publication, "link_ticket": .link, "cancel": .cancel],
        "open": ["group_decisions": .bulk, "rework": .rework, "successor": .successor, "send_result": .send,
                 "link_ticket": .link, "review_context": .context, "close": .close, "cancel": .cancel],
        "closed": ["successor": .successor, "archive": .archive, "delete": .delete],
        "canceled": ["archive": .archive, "delete": .delete],
        "archived": ["delete": .delete],
    ]

    private func display(_ state: String, retired: Bool = false, arguments: [URLQueryItem] = []) throws -> DisplayedMedia {
        var shown = DisplayedMedia()
        let header: WatchValue = .object(["id": .string("r"), "project_id": .string("p"),
            "state": .string(state), "type_retired": .boolean(retired)])
        let data: WatchValue = .object(["item": .object(["summary": header])])
        let query = ProjectionQuery(["v1", "owner", "web", "v1", "projects", "p1_70", "media", "rounds", "r"], projectID: "p")
        try shown.record(data, for: query, kind: .header)
        let item: WatchValue = .object(["task": .object(["id": .string("ticket")]), "id": .string("i"), "round_id": .string("r"), "target_id": .string("t")])
        let page: WatchValue = .object(["project_id": .string("p"), "parent_id": .string("r"), "rows": .array([item])])
        try shown.record(page, for: .init(query.path + ["items"], arguments: arguments, projectID: "p"), kind: .items)
        return shown
    }

    func testAllTwentyOneMenuEntriesAndItemLinksUseTheirNativeForms() throws {
        let general: [String: MediaSheet] = ["review_types": .reviewTypes, "new_round": .newRound]
        XCTAssertEqual(options.values.flatMap(\.keys).count + general.count, 21)
        let names = Set(options.values.flatMap(\.keys)).union(general.keys).union(["link_item_ticket"])
        XCTAssertEqual(Set(MediaSheet.names), names)
        for (state, forms) in options {
            let media = try display(state)
            for name in names {
                var expected = general[name]
                if let form = forms[name] { expected = .round(form, "r", "i") }
                if name == "link_item_ticket", forms["link_ticket"] != nil { expected = .round(.linkItem, "r", "i") }
                let actual = try? media.sheet(["sheet": name, "round": "r", "item": "i"])
                XCTAssertEqual(actual, expected, "\(state) \(name)")
            }
        }
    }

    func testWaitingItemLeavingListKeepsRoundActionsButCannotBeLinkedOrInspected() throws {
        let path = ["v1", "owner", "web", "v1", "projects", "p1_70", "media", "rounds", "r", "items"]
        let waiting = Data(#"{"dispositions":["pending"]}"#.utf8).base64EncodedString().replacingOccurrences(of: "=", with: "")
        let query = ProjectionQuery(path, arguments: [.init(name: "filter", value: waiting)], projectID: "p")
        let page: WatchValue = .object(["project_id": .string("p"), "parent_id": .string("r"), "rows": .array([])])
        for (state, forms) in options {
            var media = try display(state, arguments: query.arguments)
            let stale = ["round": "r", "item": "i"]
            XCTAssertTrue(media.listsTicket("ticket".opaqueID))
            XCTAssertEqual(try media.selection(stale).1, "i")
            try media.record(page, for: query, kind: .items)
            for (name, option) in forms {
                let request = ["sheet": name, "round": "r", "item": "i"]
                XCTAssertEqual(try media.sheet(request), .round(option, "r", nil))
            }
            XCTAssertEqual(try media.sheet(["sheet": "new_round", "round": "r", "item": "i"]), .newRound)
            XCTAssertEqual(try media.sheet(["sheet": "review_types", "round": "r", "item": "i"]), .reviewTypes)
            XCTAssertFalse(media.listsTicket("ticket".opaqueID))
            XCTAssertThrowsError(try media.selection(stale))
            XCTAssertThrowsError(try media.sheet(["sheet": "link_item_ticket", "round": "r", "item": "i"]))
            XCTAssertThrowsError(try media.inspect(["round": "r", "item": "i", "target": "t", "reference": ""], project: "p"))
        }
    }

    @MainActor
    func testAlertStartsOnItsRoundAndCannotSwitchPages() throws {
        let surface = MediaSurface(project: .init(id: "p", name: "Media"), selection: "i", round: "r")
        XCTAssertEqual(surface.start, ["project": "p", "tab": "media", "round": "r", "item": "i"])
        XCTAssertTrue(surface.capabilities.contains("open_ticket"))
        XCTAssertEqual(surface.requests["open_ticket"]?.press, true)
        XCTAssertNil(surface.requests["navigate"])
        XCTAssertFalse(surface.capabilities.contains("native_page"))
        let old = ["operation": "navigate", "round": "r", "item": "i", "number": "1", "version": "1", "view": "v"]
        XCTAssertThrowsError(try DesktopRequest(old, view: "v", after: 0))
    }

    @MainActor
    func testOnlyTheCurrentProjectsDisplayedTicketCanOpenAndItIsCheckedAgainAtConfirmation() async throws {
        let surface = MediaSurface(project: .init(id: "p", name: "Media"))
        let path = "/v1/projects/p1_70/media/rounds/r"
        let address = try PageAddress(path, route: NativeProjection.route(path, in: surface.routes))
        let summary: WatchValue = .object(["project_id": .string("p"), "id": .string("r"),
                                          "task": .object(["id": .string("ticket")])])
        try surface.delivered(PageValue(.object(["item": .object(["summary": summary])])), for: address)
        var opened: [WatchID] = []
        var confirm: (() -> Void)?
        surface.openTicket = { opened.append($0) }
        surface.confirmTicket = { confirm = $0 }
        func request(_ project: String, _ ticket: String) -> PageRequest {
            .init(kind: "open_ticket", fields: ["project_id": project, "task_id": ticket], view: UUID(), number: 1)
        }
        surface.offer(request("other", "ticket"))
        surface.offer(request("p", "other"))
        XCTAssertNil(confirm)
        let valid = request("p", "ticket")
        _ = try await surface.perform(valid)
        XCTAssertEqual(opened, [WatchID("p", "ticket")])
        surface.offer(valid)
        let accept = try XCTUnwrap(confirm)
        surface.end()
        accept()
        XCTAssertEqual(opened.count, 1)
    }

    func testUnknownStaleAndMalformedActionsStayClosed() throws {
        let media = try display("open")
        for fields in [["round": "other", "item": "i", "sheet": "close"], ["round": "r", "item": "\n", "sheet": "close"],
                       ["round": "r", "item": "", "sheet": "link_item_ticket"], ["sheet": "close"], ["item": "i", "round": "r"]] {
            XCTAssertThrowsError(try media.sheet(fields))
        }
        for name in ["group", "anything", "media_round_finish", "decision", "withdraw", "sign"] {
            XCTAssertThrowsError(try media.sheet(["sheet": name, "round": "r", "item": "i"]))
        }
        let history = try display("open", retired: true)
        XCTAssertThrowsError(try history.sheet(["round": "r", "item": "i", "sheet": "close"]))
        XCTAssertThrowsError(try media.inspect(["round": "r", "item": "i", "target": "other", "reference": ""], project: "p"))
        let request = ["view": "v", "version": "1", "number": "1", "operation": "sheet", "sheet": "close", "item": "i", "round": "r"]
        XCTAssertNoThrow(try DesktopRequest(request, view: "v", after: 0))
        for name in ["args", "sign", "method", "command_id", "project_id"] {
            var altered = request
            altered[name] = "x"
            XCTAssertThrowsError(try DesktopRequest(altered, view: "v", after: 0))
        }
    }
}
