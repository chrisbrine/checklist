import AppKit
import ChecklistSharedWeb
import ChecklistTransport
import Foundation

/// Only a trusted desk can mint a display and its controls. No other routes, files or cursors.
@MainActor
final class AdminSurface: PageSurface {
    let desk: any AdminDesk
    private let area: AdminArea
    private let binding: PageID?
    private let anchor: PageID
    private(set) var projects: [PageProject]
    private var current: (version: String, snapshot: AdminSnapshot)?
    private var epoch = 0
    private var busy = false
    private var ended = false
    private var alert: NSAlert?
    var confirm: (@MainActor (String) -> Bool)?

    init(desk: any AdminDesk, project: PageProject) {
        self.desk = desk
        area = desk.area
        binding = desk.projectID.map(PageID.init)
        anchor = PageID(project.id)
        projects = Self.canOpen(desk, project: project) ? [project] : []
    }

    static func canOpen(_ desk: any AdminDesk, project: PageProject) -> Bool {
        guard !project.id.isEmpty, desk.authorized else { return false }
        guard let owner = desk.projectID else { return desk.area == .storage }
        return PageID(owner) == PageID(project.id)
    }

    var title: String { area.title }
    var start: [String: String] { ["surface": "administration", "area": area.rawValue] }
    var capabilities: [String] { ["admin_v1"] + requests.keys.sorted() }
    let routes: [PageRoute] = []
    let replyFields: Set<String> = []
    let cursorNames: [String: String] = [:]
    let requests: [String: PageRequestRule] = [
        "admin_read": AdminSurface.rule(),
        "admin_draft": AdminSurface.rule(["snapshot": 36, "control": 64, "values": 65_536]),
        "admin_propose": AdminSurface.rule(["snapshot": 36, "control": 64], press: true),
    ]

    private static func rule(_ extra: [String: Int] = [:], press: Bool = false) -> PageRequestRule {
        let limits = extra.merging(["area": 8, "schema": 1]) { _, fixed in fixed }
        return PageRequestRule(Array(limits.keys), limits: limits, press: press)
    }

    func accepts(_ address: PageAddress) -> Bool { false }
    func delivered(_ reply: PageValue, for address: PageAddress) throws { throw PageRefusal() }
    func lists(_ file: PageFile) -> Bool { false }

    func classes(of change: PageChange) -> [String] {
        guard change.project == anchor else { return [] }
        let family = change.family ?? ""
        let relevant: Bool
        switch area {
        case .intake, .rounds:
            relevant = ProjectionInvalidationRules.changesMedia(change.family, kind: change.kind)
        case .storage:
            relevant = ["", "backup", "backup_generation", "restore", "policy", "object", "project", "project_settings",
                        "task", "ticket", "cleanup_job", "ticket_cleanup"].contains(family)
        case .settings:
            relevant = ["", "project", "project_settings", "workspace", "policy", "status", "tag", "taxonomy"].contains(family)
        }
        return relevant ? ["administration"] : []
    }

    func scope(to projects: [PageProject]) {
        guard !ended, projects.count == 1, let row = projects.first, PageID(row.id) == anchor else { return end() }
        self.projects = projects
        changed()
    }

    func changed() {
        epoch += 1
        current = nil
        if let alert, NSApp.modalWindow == alert.window { NSApp.abortModal() }
    }

    func end() {
        guard !ended else { return }
        ended = true
        changed()
        projects = []
        desk.end()
    }

    private func checkAccess() throws {
        guard !ended, !projects.isEmpty, desk.area == area,
              desk.projectID.map(PageID.init) == binding, desk.authorized else {
            end()
            throw PageRefusal()
        }
        try Task.checkCancellation()
    }

    private func matchesArea(_ request: PageRequest) -> Bool {
        request.text("schema") == "1" && request.text("area") == area.rawValue
    }

    /// VoiceOver may activate a control without a key or mouse event. Ask on the Mac,
    /// then run the same one-use proposal and the desk's normal confirmation.
    func offer(_ request: PageRequest, reply: @escaping @MainActor @Sendable ([String: String]?) -> Void) {
        let name = request.text("control")
        guard request.kind == "admin_propose", matchesArea(request),
              !busy, let shown = current, shown.version == request.text("snapshot"),
              shown.snapshot.proposals.contains(name), (try? checkAccess()) != nil else { return reply(nil) }
        busy = true
        let accepted = confirm?(name) ?? ask(name)
        busy = false
        guard current?.version == shown.version, (try? checkAccess()) != nil else { return reply(nil) }
        guard accepted else {
            current = nil
            return reply(["offered": "native"])
        }
        Task { @MainActor [weak self] in
            guard let self else { return reply(nil) }
            reply(try? await self.perform(request))
        }
    }

    private func ask(_ name: String) -> Bool {
        let prompt = NSAlert()
        alert = prompt
        defer { alert = nil }
        prompt.messageText = title
        let action = name.replacingOccurrences(of: "_", with: " ").capitalized
        let target = binding == nil ? "this installation" : projects.first?.name ?? "this project"
        prompt.informativeText = "Continue with “\(action)” for \(target)?"
        prompt.addButton(withTitle: "Cancel").keyEquivalent = "\r"
        prompt.addButton(withTitle: "Continue").keyEquivalent = ""
        return prompt.runModal() == .alertSecondButtonReturn
    }

    func perform(_ request: PageRequest) async throws -> [String: String] {
        try checkAccess()
        guard !busy, matchesArea(request) else { throw PageRefusal() }
        let before = epoch
        busy = true
        defer { busy = false }
        let snapshot = try await execute(request)
        try checkAccess()
        guard epoch == before else { throw PageRefusal() }
        let version = UUID().uuidString
        current = (version, snapshot)
        return ["schema": "1", "area": area.rawValue, "snapshot": version, "payload": snapshot.json]
    }

    private func execute(_ request: PageRequest) async throws -> AdminSnapshot {
        if request.kind == "admin_read" {
            current = nil
            return try await desk.read()
        }
        guard let shown = current, shown.version == request.text("snapshot") else { throw PageRefusal() }
        // Consume before crossing the actor boundary, even if native confirmation fails.
        current = nil
        let name = request.text("control")
        switch request.kind {
        case "admin_draft":
            guard let limits = shown.snapshot.drafts[name] else { throw PageRefusal() }
            let values = try AdminFields.decode(request.text("values"), limits: limits)
            return try await desk.draft(name, values: values)
        case "admin_propose":
            guard shown.snapshot.proposals.contains(name) else { throw PageRefusal() }
            return try await desk.propose(name)
        default: throw PageRefusal()
        }
    }
}
