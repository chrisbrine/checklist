@testable import ChecklistNeedsYou
@testable import ChecklistTestFixtures
import AppKit
import ImageIO
import SwiftUI
import UniformTypeIdentifiers
import XCTest
@testable import ChecklistApp
@testable import ChecklistEvidence
import ChecklistMedia
@testable import ChecklistOwner
import ChecklistStyle
@testable import ChecklistTransport

@MainActor
final class NeedsYouRenderTests: XCTestCase {
    func testFixtureMatrix() throws {
        guard let folderPath = ProcessInfo.processInfo.environment["CHECKLIST_NEEDS_YOU_EVIDENCE"] else {
            throw XCTSkip("Set CHECKLIST_NEEDS_YOU_EVIDENCE to render the fixture matrix.")
        }
        let folder = URL(fileURLWithPath: folderPath, isDirectory: true)
        let data = try Data(contentsOf: folder.appendingPathComponent("fixture.json"))
        let fixture = try JSONDecoder().decode(WatchValue.self, from: data)
        let package = ProcessInfo.processInfo.environment["CHECKLIST_P2_RENDER"] == "1"
        let states = NeedsYouRenderState.allCases.filter { package || $0 != .yourTickets }
        for state in states {
            try renderMatrix(for: state, fixture: fixture, folder: folder)
        }
    }

    func testRequestInstructionsReadNestedFormExplanation() throws {
        let entry = try InboxEntry(wire(fixtureEntry("request", "request-1")))
        var data = requestRow(withReview: false)
        data["spec"] = ["questions": [], "explanation": "Keep this instruction with the questions."]
        let request = try OwnerRequest(entry: entry, request: wire(data), review: .null)
        XCTAssertEqual(request.instructions, "Keep this instruction with the questions.")
    }

    func testEvidenceComparisonRender() throws {
        let environment = ProcessInfo.processInfo.environment
        guard environment["CHECKLIST_P2_RENDER"] == "1",
              let path = environment["CHECKLIST_NEEDS_YOU_EVIDENCE"] else {
            throw XCTSkip("Set the P2 fixture environment to render the image comparison.")
        }
        let folder = URL(fileURLWithPath: path, isDirectory: true)
        let originals = ["previous.gif", "current.gif"].map { folder.appendingPathComponent($0) }
        let player = try XCTUnwrap(EvidenceFramePreview.comparison(originals))
        for mode in [ColorScheme.light, .dark] {
            let scene = evidenceComparisonScene(player).environment(\.colorScheme, mode)
            let image = try snapshot(scene, size: CGSize(width: 1280, height: 800), mode: mode, settle: true)
            let appearance = mode == .light ? "light" : "dark"
            XCTAssertEqual(image.width, 1280)
            XCTAssertEqual(image.height, 800)
            try write(image, to: folder.appendingPathComponent("restored-evidence-comparison-\(appearance)-1280x800.png"))
        }
    }

    private func evidenceComparisonScene(_ player: AnyView) -> some View {
        VStack(alignment: .leading, spacing: Spacing.group) {
            comparisonHeader
            player
        }
        .padding(Spacing.page)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .background(.background)
    }

    private var comparisonHeader: some View {
        HStack {
            heading("Compare originals")
            Spacer()
            Button("Done") {}
        }
    }

    func testSavedAnswersUseLabelsOnlyFromTheirOwnForm() throws {
        let entry = try InboxEntry(wire(fixtureEntry("request", "request-1")))
        let request = try OwnerRequest(entry: entry, request: wire(requestRow(withReview: false)), review: .null)
        let history = OwnerResponseHistory(request: request)
        let answer = try wire(["question_id": "choice", "option_ids": ["one"]])
        XCTAssertEqual(history.question(for: answer, in: try wire(["form_revision": 7]))?.options.first?.title, "First")
        XCTAssertNil(history.question(for: answer, in: try wire(["form_revision": 6])))
        XCTAssertNil(history.question(for: answer, in: try wire(["form_revision": 7, "form_identity": "older"])))
    }

    private func renderMatrix(for state: NeedsYouRenderState, fixture: WatchValue, folder: URL) throws {
        let scene = try NeedsYouFixtureScene(state: state, fixture: fixture)
        for appearance in [ColorScheme.light, .dark] {
            try render(scene, mode: appearance, folder: folder)
        }
    }

    private func render(_ scene: NeedsYouFixtureScene, mode: ColorScheme, folder: URL) throws {
        let appearance = mode == .light ? "light" : "dark"
        let sizes = ProcessInfo.processInfo.environment["CHECKLIST_P2_RENDER"] == "1"
            ? [CGSize(width: 1280, height: 800)]
            : [CGSize(width: 1280, height: 800), CGSize(width: 1600, height: 1000)]
        for size in sizes {
            let name = "restored-\(scene.state.rawValue)-\(appearance)-\(Int(size.width))x\(Int(size.height)).png"
            let hosted = scene.environment(\.colorScheme, mode)
            let image = try snapshot(hosted, size: size, mode: mode)
            XCTAssertEqual(image.width, Int(size.width), name)
            XCTAssertEqual(image.height, Int(size.height), name)
            try write(image, to: folder.appendingPathComponent(name))
        }
    }


    @MainActor private func snapshot<Content: View>(
        _ content: Content, size: CGSize, mode: ColorScheme, settle: Bool = false
    ) throws -> CGImage {
        // ImageRenderer cannot directly draw AppKit-backed controls. Capture them in an
        // unordered hosting window before rendering the complete SwiftUI image.
        let bounds = CGRect(origin: .zero, size: size)
        let host = NSHostingView(rootView: content.frame(width: size.width, height: size.height))
        let window = NSWindow(contentRect: bounds, styleMask: [.borderless], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.appearance = NSAppearance(named: mode == .light ? .aqua : .darkAqua)
        window.contentView = host
        defer { window.contentView = nil; window.close() }
        host.frame = bounds
        host.layoutSubtreeIfNeeded()
        if settle {
            RunLoop.current.run(until: Date().addingTimeInterval(0.15))
            host.layoutSubtreeIfNeeded()
        }
        let bitmap = try XCTUnwrap(host.bitmapImageRepForCachingDisplay(in: bounds))
        host.cacheDisplay(in: bounds, to: bitmap)
        let pixels = try XCTUnwrap(bitmap.cgImage)
        let renderer = ImageRenderer(content: Image(decorative: pixels, scale: CGFloat(pixels.width) / size.width)
            .frame(width: size.width, height: size.height))
        renderer.scale = 1
        return try XCTUnwrap(renderer.cgImage)
    }

    private func write(_ image: CGImage, to url: URL) throws {
        let destination = try XCTUnwrap(CGImageDestinationCreateWithURL(url as CFURL, UTType.png.identifier as CFString,
                                                                       1, nil))
        CGImageDestinationAddImage(destination, image, nil)
        XCTAssertTrue(CGImageDestinationFinalize(destination), url.lastPathComponent)
    }
}

private enum NeedsYouRenderState: String, CaseIterable {
    case pending, answered, error
    case yourTickets = "your-tickets"

    var status: InboxStatus { self == .answered ? .answered : .open }
}

private struct NeedsYouFixtureScene: View {
    let state: NeedsYouRenderState
    let request: OwnerRequest
    let entries: [InboxEntry]
    let ticketRows: [OwnerTicketPage.Ticket]
    @State private var draft: RequestDraft

    init(state: NeedsYouRenderState, fixture: WatchValue) throws {
        self.state = state
        let title = try fixture.requiredText("title")
        var projection = fixtureEntry("request", "request-1", status: state.status.rawValue)
        projection["title"] = title
        projection["project_name"] = "Sample Project"
        projection["requester_display"] = "Fixture agent"
        projection["blocking"] = state != .answered
        let entry = try InboxEntry(wire(projection))
        var data = fixture.fields
        if state == .answered {
            data["state"] = .string("answered")
            data["owner_actions"] = .array([])
            data["responses"] = .array([fixture["saved"]])
        }
        request = try OwnerRequest(entry: entry, request: .object(data), review: .null)
        entries = state == .answered ? [entry] : try [entry, Self.approval(), Self.review()]
        ticketRows = try [["id": "ticket-1", "key": "PX-31", "title": "Check the prototype"],
                          ["id": "ticket-2", "key": "PX-32", "title": "Review the revised export"]].map { row in
            try OwnerTicketPage.Ticket(wire(row.merging(["project_id": "p"]) { value, _ in value }))
        }
        _draft = State(initialValue: RequestDraft(selections: ["cta".opaqueID: ["quick".opaqueID]]))
    }

    var body: some View {
        HStack(spacing: 0) {
            WorkspaceSidebar(watcher: WatchModel(), destination: .needsYou,
                             inboxCount: count, connectionLabel: "Connected", select: { _, _ in })
                .frame(width: 224)
            Divider()
            OwnerInboxLayout(count: count, hasDetail: state != .yourTickets, refresh: {}) {
                VStack(alignment: .leading, spacing: Spacing.group) {
                    OwnerInboxSectionPicker(showTickets: .constant(state == .yourTickets))
                    fixtureList
                }
            } detail: {
                fixtureDetail
            }
        }
        .background(.background)
    }

    @ViewBuilder private var fixtureList: some View {
        if state == .yourTickets {
            OwnerTicketRows(count: 2, rows: ticketRows, open: { _ in }) { EmptyView() }
                .padding(.horizontal, Spacing.page)
        } else {
            OwnerInboxQueue(status: .constant(state.status), entries: entries, history: [],
                            selected: request.entry.id, select: { _ in })
                .padding(.horizontal, Spacing.page)
        }
    }

    private var count: Int { state == .answered ? 2 : entries.count }

    private var fixtureDetail: some View {
        OwnerInboxDetail(entry: request.entry, close: {}) {
            HStack {
                Button("Sample Project") {}
                Button("PX-1") {}
            }
            .buttonStyle(.link).checklistFont(.micro)
        } content: {
            VStack(spacing: 0) {
                requestScroll
                if state != .answered { footer }
            }
        }
    }

    private var requestScroll: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: Spacing.group) {
                if state == .error {
                    OwnerIssueBanner(ownerIssue(ClientError.signingUnavailable))
                }
                if state == .answered {
                    OwnerReceiptView(result: .committed("fixture-command", .object(["pickup_pending": .boolean(true)])),
                                     title: "Request action")
                }
                OwnerRequestForm(request: request, draft: $draft, canRespond: true) {
                    EmptyView()
                } attachments: {
                    EmptyView()
                }
                Button("Check for changes") {}
            }
            .ownerDetailWidth()
        }
    }

    private var footer: some View {
        VStack(spacing: 0) {
            Divider()
            OwnerRequestFooter(actions: request.allowed, unavailable: [], respond: { _ in })
        }
    }

    private static func approval() throws -> InboxEntry {
        var row = fixtureEntry("approval", "approval-1")
        row["title"] = "Approve the test machine"
        row["project_name"] = "Sample Project"
        return try InboxEntry(wire(row))
    }

    private static func review() throws -> InboxEntry {
        var row = fixtureEntry("review", "review-1")
        row["request_id"] = "request-2"
        row["title"] = "Verify the walkthrough"
        row["project_name"] = "Sample Project"
        return try InboxEntry(wire(row))
    }
}
