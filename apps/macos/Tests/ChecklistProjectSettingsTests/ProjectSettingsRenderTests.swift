import AppKit
import ChecklistOwner
import ChecklistStyle
import ChecklistTransport
import SwiftUI
import XCTest
@testable import ChecklistProjectSettings

final class ProjectSettingsRenderTests: XCTestCase {
    @MainActor
    func testRenderProjectSettingsScreens() async throws {
        guard let path = ProcessInfo.processInfo.environment["CHECKLIST_P3_RENDER_DIR"] else {
            throw XCTSkip("Set CHECKLIST_P3_RENDER_DIR for native fixture renders")
        }
        let folder = URL(filePath: path, directoryHint: .isDirectory)
        let fixture = try ProjectSettingsFixture()
        let artwork = try Data(contentsOf: folder.appending(path: "fixture-icon.png"))
        let icons = IconReadScenario(fixture: fixture, bytes: artwork, substituteAfterFirst: false)
        fixture.configure { request, reply in icons.reply(request, reply) }
        let surfaces = ProcessInfo.processInfo.environment["CHECKLIST_P3_RENDER_SURFACES"] ?? ""
        let remotePanels = Set(surfaces.split(separator: ",").map(String.init))
        try await fixture.run { channel in
            let render = try SettingsScreens(folder: folder, channel: channel, icons: icons)
            for dark in [false, true] { try await render.capture(dark: dark, limitedTo: remotePanels) }
        }
        XCTAssertTrue(icons.leases.values.contains(true))
        XCTAssertTrue(icons.transfers.values.contains(true))
    }
}

@MainActor
private struct SettingsScreens {
    let folder: URL
    let channel: ProjectSettingsClient
    let project: WatchValue
    let reader: ProjectIconReader

    init(folder: URL, channel: ProjectSettingsClient, icons: IconReadScenario) throws {
        self.folder = folder
        self.channel = channel
        var values = try icons.project(withAsset: true).fields
        values["brief"] = .string("Check the release candidate against the approved asset list.")
        values["pinned_decisions"] = .array([.object([
            "id": .string("fixture-decision"), "title": .string("Release artwork"),
            "body": .string("Use the approved artwork for the release sidebar."),
            "task_kinds": .array([.string("asset")])
        ])])
        project = .object(values)
        reader = .init(client: channel.client, scope: channel.scope, project: ProjectSettingsFixture.project, generation: "3")
    }

    func capture(dark: Bool, limitedTo: Set<String>) async throws {
        let projectID = ProjectSettingsFixture.project
        if limitedTo.isEmpty || limitedTo.contains("identity") {
            try await save("identity", dark: dark, ProjectSettingsSheet(project: project, client: channel.client)
                .environment(\.projectIconReaders, [projectID.opaqueID: reader])
                .environment(\.administrationPresenter, { request in
                    XCTAssertEqual(request.place, .settings)
                    return AnyView(Text("Project editor"))
                }))
        }
        if limitedTo.isEmpty || limitedTo.contains("picker") { try await picker(dark: dark) }
        guard limitedTo.isEmpty else { return }
        try await save("create", dark: dark, NewProjectSheet(client: channel.client) { _ in })
        try await save("archive", dark: dark, ProjectRenderPanel(title: "Tickets") {
            ArchivedProjectBanner(project: archived, client: channel.client, refresh: {})
        })
    }

    private func picker(dark: Bool) async throws {
        let id = ProjectSettingsFixture.project
        try await save("picker", dark: dark, ProjectPickerChoices(
            projects: [project, .object(["id": .string("fixture-2"), "name": .string("Field Notes"),
                                        "icon": .string("leaf"), "accent": .string("green")])],
            currentID: id, select: { _ in }, create: {}, settings: {}
        ).environment(\.projectIconReaders, [id.opaqueID: reader]))
    }

    private var archived: WatchValue {
        var value = project.fields
        value["archived"] = .boolean(true)
        return .object(value)
    }

    private func save(_ name: String, dark: Bool, _ content: some View) async throws {
        let scheme: ColorScheme = dark ? .dark : .light
        let bounds = CGRect(x: 0, y: 0, width: 1280, height: 800)
        let window = NSWindow(contentRect: bounds, styleMask: .borderless, backing: .buffered, defer: false)
        window.appearance = NSAppearance(named: dark ? .darkAqua : .aqua)
        window.isReleasedWhenClosed = false
        let host = NSHostingView(rootView: content
            .frame(maxWidth: 850, maxHeight: 710).background(.background, in: .rect(cornerRadius: 14))
            .frame(width: bounds.width, height: bounds.height).background(Color(nsColor: .windowBackgroundColor))
            .environment(\.colorScheme, scheme))
        window.contentView = host
        defer { window.close() }
        try await Task.sleep(for: .milliseconds(600))
        host.layoutSubtreeIfNeeded()
        let bitmap = try XCTUnwrap(host.bitmapImageRepForCachingDisplay(in: bounds))
        host.cacheDisplay(in: bounds, to: bitmap)
        let canvas = try XCTUnwrap(bitmap.cgImage)
        let renderer = ImageRenderer(content: Image(decorative: canvas, scale: CGFloat(canvas.width) / bounds.width))
        let image = try XCTUnwrap(renderer.cgImage)
        XCTAssertEqual(image.width, 1280)
        XCTAssertEqual(image.height, 800)
        let output = try XCTUnwrap(NSBitmapImageRep(cgImage: image).representation(using: .png, properties: [:]))
        try output.write(to: folder.appending(path: "remote-\(name)-\(dark ? "dark" : "light").png"))
    }
}

private struct ProjectRenderPanel<Content: View>: View {
    let title: String
    @ViewBuilder let content: () -> Content

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            heading(title)
            ScrollView {
                VStack(alignment: .leading, spacing: Spacing.section, content: content)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .padding(Spacing.page)
        .frame(width: 720, height: 625)
    }
}
