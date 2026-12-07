import AppKit
import Observation
import SwiftUI
import XCTest
@testable import ChecklistApp
import ChecklistOverview
import ChecklistTransport

@MainActor
final class AgentPresentationTests: XCTestCase {
    func testLocalCalendarLabelsAndFullDateTooltips() throws {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = try XCTUnwrap(TimeZone(secondsFromGMT: -8 * 3600))
        let dates = AgentDates(calendar: calendar)
        let now = try XCTUnwrap(AgentWireTime.date("2026-12-07T22:00:00Z"))
        let today = try XCTUnwrap(dates.format("2026-12-07T16:42:00.000Z", now: now))
        XCTAssertEqual(today.short, "Today 8:42 AM")
        XCTAssertTrue(today.full.contains("December 7, 2026"))
        XCTAssertTrue(today.full.contains("8:42:00 AM"))
        XCTAssertEqual(dates.format("2026-12-06T23:10:00Z", now: now)?.short, "Yesterday 3:10 PM")
        XCTAssertEqual(dates.format("2026-12-05T23:10:00Z", now: now)?.short, "Dec 5, 3:10 PM")
        XCTAssertEqual(dates.format("2026-12-07T06:00:00Z", now: now)?.short, "Yesterday 10:00 PM")
        XCTAssertNil(dates.format("not a date", now: now))
        XCTAssertNil(dates.format(nil, now: now))
    }

    func testEntireAgentRowOpensAndCloseEscapeOrOutsideDismisses() async throws {
        let host = try AgentFixtureWindow()
        defer { host.close() }
        host.beginInteraction()
        try await host.layout()

        try host.click(x: 465, top: 125)
        try await host.layout()
        XCTAssertEqual(try XCTUnwrap(host.probe.selected), .init("p", "avery"))

        try host.click(x: 958, top: 31)
        try await host.layout()
        XCTAssertNil(host.probe.selected, "Close button must dismiss the overview")

        try host.click(x: 465, top: 125)
        try await host.layout()
        XCTAssertNotNil(host.probe.selected)
        try host.escape()
        try await host.layout()
        XCTAssertNil(host.probe.selected, "Escape must dismiss the overview")

        try host.click(x: 465, top: 125)
        try await host.layout()
        XCTAssertNotNil(host.probe.selected)
        try host.click(x: 80, top: 300)
        try await host.layout()
        XCTAssertNil(host.probe.selected, "A click outside the panel must dismiss it")
        XCTAssertEqual(host.probe.dismissals, 3)
    }

    func testKeyboardFocusMovesIntoPanelAndRestoresTheOpeningRow() async throws {
        let host = try AgentFixtureWindow()
        defer { host.close() }
        host.beginInteraction()
        try await host.layout()
        try host.click(x: 465, top: 125)
        try await host.layout()
        let expected = AgentRosterRowID("p", "avery")
        XCTAssertEqual(host.probe.selected, expected)
        XCTAssertEqual(host.probe.readFocus?(), .close)

        try host.escape()
        try await host.layout()
        XCTAssertNil(host.probe.selected)
        XCTAssertEqual(host.probe.readFocus?(), .row(expected), "Focus must return to the exact opening roster row")
    }

    func testRenderAgentRosterAndOpenOverview() async throws {
        guard let path = ProcessInfo.processInfo.environment["CHECKLIST_AGENTS_EVIDENCE"] else {
            throw XCTSkip("Set CHECKLIST_AGENTS_EVIDENCE to capture synthetic Agents PNGs.")
        }
        let output = URL(fileURLWithPath: path, isDirectory: true)
        let host = try AgentFixtureWindow()
        defer { host.close() }
        XCTAssertEqual(host.fixture.roster.count, 2)
        let agents = host.fixture.roster.flatMap { $0.computers.flatMap(\.agents) }
        XCTAssertEqual(agents.count, 4)
        XCTAssertEqual(agents.filter { !$0.active }.count, 1)
        try await host.layout()
        try host.render(output.appending(path: "agents-roster.png"))
        host.probe.selected = .init("p", "avery")
        try await host.layout()
        try host.render(output.appending(path: "agent-session-overview.png"))
        let legacy = try AgentFixtureWindow(legacy: true)
        defer { legacy.close() }
        try await legacy.layout()
        try legacy.render(output.appending(path: "agents-legacy-fallback.png"))
    }

    func testFlatRowsSortByComputerProjectAndAgentAndPreserveScopedDuplicates() throws {
        let fixture = try AgentPresentationFixture()
        let shared = AgentRosterProject(project: .init(id: "another", name: "A second project"),
                                        computers: fixture.roster[0].computers)
        let rows = AgentRosterEntry.ordered([fixture.roster[1], fixture.roster[0], shared])
        XCTAssertEqual(rows.map(\.agent.session.label), ["Avery", "Bailey", "Avery", "Bailey", "Casey", "Morgan"])
        XCTAssertEqual(rows.map(\.project.name), ["A second project", "A second project", "Orbit Studio", "Orbit Studio",
                                                   "Relay Studio", "Relay Studio"])
        XCTAssertEqual(rows.map(\.computer.label), Array(repeating: "Design Studio Mac", count: 4) + ["Render Node", "Render Node"])
        XCTAssertEqual(Set(rows.map(\.id)).count, rows.count)
        XCTAssertEqual(rows.first?.computer.legacyIssuer, nil)
    }

    func testPhysicalComputerActionIdentityRejectsDerivedAndLegacyTargets() throws {
        let id = "ab000000-0000-4000-8000-000000000011"
        let named = try AgentRosterComputer(wire(["computer_id": id, "name": "Desk", "name_source": "reported"]), project: nil)
        XCTAssertEqual(named.physicalComputerID, id)
        let upper = try AgentRosterComputer(wire(["computer_id": id.uppercased(), "name_source": "reported"]), project: nil)
        XCTAssertNil(upper.physicalComputerID)
        let derived = try AgentRosterComputer(wire(["computer_id": "legacy:hash", "name": "ab12cd34ef56", "name_source": "derived"]), project: nil)
        XCTAssertEqual(derived.label, "ab12cd34ef56")
        XCTAssertNil(derived.nameHelp)
        XCTAssertNil(derived.physicalComputerID)
        let legacy = try AgentRosterComputer(wire(["machine_id": id, "label": "Computer"]), project: nil)
        XCTAssertEqual(legacy.label, "Unnamed computer")
        XCTAssertEqual(legacy.nameHelp, "ab000000…00000011")
        XCTAssertNil(legacy.physicalComputerID)
    }

    func testWorkRoleLineSeparatesClaimAndStatementAndHandlesMissingRoles() throws {
        let item = ["kind": "triage", "id": "plan", "key": "Release", "title": "Release", "status": "active"]
        let stated: [String: Any] = ["stated_role": ["role": "planner"]]
        let claimed: [String: Any] = ["role": "orchestrator"]
        let cases: [([String: Any], String?)] = [(claimed.merging(stated) { current, _ in current }, "Orchestrator · stated: Planner"),
                                                (claimed, "Orchestrator"), (stated, "stated: Planner"), ([:], nil)]
        for (roles, expected) in cases {
            let row = item.mapValues { $0 as Any }.merging(roles) { current, _ in current }
            XCTAssertEqual(try AgentWorkItem(wire(row), project: "p")?.roleSummary, expected)
        }
    }
}

@MainActor @Observable
private final class AgentFixtureSelection {
    var selected: AgentRosterRowID?
    var dismissals = 0
    @ObservationIgnored var readFocus: (() -> AgentRosterFocus?)?

    func dismiss() {
        selected = nil
        dismissals += 1
    }
}

@MainActor
private final class AgentFixtureWindow {
    let probe = AgentFixtureSelection()
    let fixture: AgentPresentationFixture
    private let window: NSWindow
    private let host: NSHostingView<AgentFixtureSurface>
    private let bounds = CGRect(x: 0, y: 0, width: 980, height: 700)

    init(legacy: Bool = false) throws {
        _ = NSApplication.shared
        fixture = try AgentPresentationFixture(legacy: legacy)
        window = NSWindow(contentRect: bounds, styleMask: [.titled], backing: .buffered, defer: false)
        host = NSHostingView(rootView: AgentFixtureSurface(fixture: fixture, probe: probe))
        window.title = "Checklist · Synthetic Agents Fixture"
        window.isReleasedWhenClosed = false
        window.contentView = host
        host.frame = bounds
        window.makeFirstResponder(host)
    }

    func layout() async throws {
        try await Task.sleep(for: .milliseconds(270))
        host.layoutSubtreeIfNeeded()
    }

    func beginInteraction() {
        // Native pointer dispatch needs an ordered window. Keep the fixture offscreen.
        window.setFrameOrigin(NSPoint(x: -2000, y: -2000))
        window.orderBack(nil)
        window.makeKey()
        window.makeFirstResponder(host)
    }

    func close() {
        window.contentView = nil
        window.close()
    }

    func render(_ path: URL) throws {
        let bitmap = try XCTUnwrap(host.bitmapImageRepForCachingDisplay(in: bounds))
        host.cacheDisplay(in: bounds, to: bitmap)
        let png = try XCTUnwrap(bitmap.representation(using: .png, properties: [:]))
        try png.write(to: path, options: .atomic)
    }

    func click(x: CGFloat, top: CGFloat) throws {
        let y = host.isFlipped ? top : bounds.height - top
        let point = host.convert(NSPoint(x: x, y: y), to: nil)
        for type in [NSEvent.EventType.leftMouseDown, .leftMouseUp] {
            let event = try XCTUnwrap(NSEvent.mouseEvent(with: type, location: point, modifierFlags: [],
                timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
                context: nil, eventNumber: 1, clickCount: 1, pressure: type == .leftMouseDown ? 1 : 0))
            window.sendEvent(event)
        }
    }

    func escape() throws { try press("\u{1b}", key: 53) }

    private func press(_ chars: String, key: UInt16) throws {
        for type in [NSEvent.EventType.keyDown, .keyUp] {
            let event = try XCTUnwrap(NSEvent.keyEvent(with: type, location: .zero, modifierFlags: [],
                timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber, context: nil,
                characters: chars, charactersIgnoringModifiers: chars, isARepeat: false, keyCode: key))
            if type != .keyDown || !host.performKeyEquivalent(with: event) { window.sendEvent(event) }
        }
    }
}

private struct AgentFixtureSurface: View {
    let fixture: AgentPresentationFixture
    let probe: AgentFixtureSelection

    var body: some View {
        AgentRosterSurface(entries: AgentRosterEntry.ordered(fixture.roster), selected: probe.selected, actions: actions) {
            header
        } panel: { focus in
            panel(focus)
        }
        .environment(\.colorScheme, .light)
        .background(.background)
    }

    private var actions: AgentRosterActions {
        .init(dismiss: probe.dismiss) { agent, project in probe.selected = .init(project, agent.session.id) }
    }

    private var header: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            HStack {
                Text("Agents").checklistFont(.pageTitle)
                Spacer()
                Text("All Projects").foregroundStyle(.secondary)
            }
            Toggle("Show quiet agents", isOn: .constant(true))
        }
    }

    private func panel(_ focus: FocusState<AgentRosterFocus?>.Binding) -> some View {
        let content = AgentPanelContent(session: fixture.overview.agent.session, overview: fixture.overview, issue: nil, loading: false)
        var actions = AgentPanelActions(available: true, close: probe.dismiss, currentWork: {}, sendNote: {}, open: { _ in })
        actions.computerAction = { _ in }
        return AgentSessionPanel(content: content, actions: actions, focus: focus) {
            VStack(alignment: .leading, spacing: Spacing.tight) {
                Text("Received").checklistFont(.sectionTitle)
                Text("Morgan · Owner direction").checklistFont(.caption).foregroundStyle(.secondary)
                Text("Please check the archived examples before handing off the new cut.").checklistFont(.callout)
            }
        }
        .onAppear { probe.readFocus = { focus.wrappedValue } }
    }
}

private struct AgentPresentationFixture {
    let roster: [AgentRosterProject]
    let overview: AgentSessionOverview

    init(legacy: Bool = false) throws {
        let computer = legacy ? ["machine_id": "synthetic-studio-grant", "label": "Design Studio Mac", "platform": "macos"] :
            ["computer_id": "00000000-0000-4000-8000-000000000011", "name": "Design Studio Mac", "platform": "macos",
             "name_source": "reported"]
        let avery = Self.agent("avery", label: "Avery", provider: "codex", work: [
            ["kind": "triage", "id": "launch", "key": "Launch review", "title": "Launch review", "status": "active",
             "role": "orchestrator", "since": Self.today, "stated_role": Self.role("planner")],
            ["kind": "ticket", "id": "flyby", "key": "ORB-24", "title": "Verify the launch camera", "status": "review",
             "role": "reviewer", "since": Self.yesterday, "stated_role": Self.role("tester")],
        ])
        let bailey = Self.agent("bailey", label: "Bailey", provider: "claude", work: [
            ["kind": "ticket", "id": "orbit", "key": "ORB-21", "title": "Tune orbit controls", "status": "active",
             "role": "implementer", "since": Self.today],
        ])
        let casey = Self.agent("casey", label: "Casey", provider: "claude", work: [
            ["kind": "ticket", "id": "overview", "key": "CTL-12", "title": "Check the shortcuts", "status": "active",
             "role": "implementer", "since": Self.yesterday],
        ])
        let morgan = Self.agent("morgan", label: "Morgan", provider: "codex", state: "quiet")
        let p = try Self.project("p", name: "Orbit Studio", computer: computer, agents: [avery, bailey])
        let render = legacy ? ["machine_id": "synthetic-render-grant", "label": "Computer", "platform": "linux"] :
            ["computer_id": "00000000-0000-4000-8000-000000000012", "name": "Render Node", "platform": "linux",
             "name_source": "reported"]
        let q = try Self.project("q", name: "Relay Studio", computer: render, agents: [casey, morgan])
        roster = [p, q].sorted { $0.name < $1.name }
        var detail = avery
        detail["computer"] = computer
        detail["projects"] = [["id": "p", "name": "Orbit Studio"]]
        detail["received"] = ["items": [], "has_more": false, "next_cursor": NSNull()]
        overview = try AgentSessionOverview(wire(detail), session: "avery", project: "p")
    }

    private static func project(_ id: String, name: String, computer: [String: String],
                                agents: [[String: Any]]) throws -> AgentRosterProject {
        var machine = computer.mapValues { $0 as Any }
        machine["agents"] = agents
        return try AgentRosterProject(wire(["project_id": id, "project_name": name, "computers": [machine]]))
    }

    private static func agent(_ id: String, label: String, provider: String, state: String = "active",
                              work: [[String: Any]] = []) -> [String: Any] {
        ["session_id": id, "label": label, "provider": provider, "model": provider == "codex" ? "Sol" : "Sonnet",
         "state": state, "started_at": yesterday, "last_seen": state == "active" ? today : yesterday,
         "stated_role": id == "avery" ? role("orchestrator") as Any : NSNull(), "work": work]
    }

    private static func role(_ role: String) -> [String: Any] {
        ["role": role, "note": "Review and coordinate the launch pass.", "stated_at": today]
    }

    private static let today = Date.now.ISO8601Format()
    private static let yesterday = Date.now.addingTimeInterval(-86_400).ISO8601Format()
}
