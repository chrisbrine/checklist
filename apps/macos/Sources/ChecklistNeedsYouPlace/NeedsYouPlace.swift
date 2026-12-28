import ChecklistNeedsYou
import ChecklistOwner
import ChecklistPreferences
import ChecklistSharedNeedsYou
import ChecklistSharedWeb
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

package struct NeedsYouPlace: View {
    let watcher: WatchModel
    let inbox: OwnerInboxModel
    let client: ChecklistClient
    let visit: NeedsYouVisit
    let events: DesktopEvents?
    let openStorage: (StorageLink) -> Void
    let openTicket: (WatchID) -> Void
    let openProject: (String) -> Void
    @State private var backupAttentionReader = UUID()
    @State private var nativeRequest: RequestTarget?
    @State private var showsReceipts = false

    package init(watcher: WatchModel, inbox: OwnerInboxModel, host: (ChecklistClient, NeedsYouVisit, DesktopEvents?),
                 openStorage: @escaping (StorageLink) -> Void,
                 links: (ticket: (WatchID) -> Void, project: (String) -> Void)) {
        (self.watcher, self.inbox, (client, visit, events)) = (watcher, inbox, host)
        (self.openStorage, self.openTicket, self.openProject) = (openStorage, links.ticket, links.project)
    }

    private var isShared: Bool { visit.preference.shared && events != nil && watcher.projects.value?.isEmpty == false }

    package var body: some View {
        VStack(spacing: Spacing.none) {
            StorageBackupAttentionView(client: StorageClient(client, namespace: backupAttentionReader),
                                       refreshID: watcher.storageInvalidationID, open: openStorage)
                .id(ObjectIdentifier(client))
            bar
            if isShared, let events {
                SharedNeedsYou(projects: projects, host: (client, events), visit: visit, refreshID: inbox.refreshID,
                               links: .init(ticket: openTicket, project: openProject, sheet: { _ in showsReceipts = true }))
                    .id(ObjectIdentifier(client))
            } else { native }
        }
        .environment(\.evidencePlayback, .init(image: { AnyView(EvidenceFramePreview(url: $0)) },
                                                comparison: EvidenceFramePreview.comparison))
        .environment(\.requestProjectNames, Dictionary(watcher.projects.value?.map { ($0.id.project.opaqueID, $0.title) } ?? []) { first, _ in first })
        .task(id: visit.turn) { await follow() }
        .onChange(of: nativeRequest) { _, target in if let target, !isShared { visit.open = target } }
        .onChange(of: visit.preference.shared) { visit.switched() }
        .sheet(isPresented: $showsReceipts, onDismiss: { if isShared { inbox.setOpen(false) } }) {
            VStack {
                native
                Button("Done") { showsReceipts = false }.keyboardShortcut(.cancelAction).padding(Spacing.control)
            }.frame(width: 900, height: 640)
        }
    }

    private var bar: some View {
        HStack {
            Text(visit.notice ?? visit.preference.reason ?? "").foregroundStyle(.secondary).accessibilityAddTraits(.isStaticText)
            Spacer(minLength: 0)
            if events != nil { PageSwitch(preference: visit.preference, page: "Needs You") }
        }.padding(.horizontal, Spacing.section).padding(.top, Spacing.small)
    }

    private var native: some View {
        OwnerInboxView(model: inbox, client: client, visibleProjects: visibleProjects, openTicket: openTicket, openProject: openProject)
            .environment(\.ownerInboxLink, visit.link)
            .onPreferenceChange(CurrentOwnerRequest.self) { nativeRequest = $0 }
    }

    private func follow() async {
        guard let wish = visit.takeWish() else { return }
        switch wish {
        case .count:
            let arrival = await visit.arrival(client, visible: visibleProjects, shared: isShared)
            if !Task.isCancelled { visit.lead(to: arrival) }
        case .link(nil):
            visit.lead(to: .list)
            visit.notice = "Open the request from the list."
        case .link(let target?):
            // An alert can start the app. Before the projects are read only the request itself knows better.
            if visibleProjects?.contains(target.project) != false { visit.show(target) }
            else { visit.notice = "This request is no longer available." }
        }
    }

    private var projects: [PageProject] {
        (watcher.projects.value ?? []).map { PageProject(id: $0.id.project, name: $0.title) }
    }

    private var visibleProjects: Set<OpaqueID>? {
        watcher.projects.value.map { Set($0.map(\.id.project.opaqueID)) }
    }
}

/// The shared page with the strip of the app below it. Nothing on the strip comes from the page.
private struct SharedNeedsYou: View {
    let projects: [PageProject]
    let client: ChecklistClient
    let events: DesktopEvents
    let visit: NeedsYouVisit
    let refreshID: UUID
    @State private var bridge: NeedsYouBridge

    init(projects: [PageProject], host: (ChecklistClient, DesktopEvents), visit: NeedsYouVisit, refreshID: UUID,
         links: NeedsYouBridge.Links) {
        (self.projects, (client, events), self.visit, self.refreshID) = (projects, host, visit, refreshID)
        _bridge = State(initialValue: NeedsYouBridge(client, visit: visit, links: links))
    }

    var body: some View {
        VStack(spacing: Spacing.none) {
            SharedPage("needs_you", in: pages, projects: projects, host: (client, events), window: (visit.preference, bridge.commands))
            if let offer = bridge.offered { NeedsYouOfferBar(offer) { bridge.offered = nil }.id(offer.id) }
            if let session = bridge.session { AnswerStrip(session: session).id(ObjectIdentifier(session.desk)) }
        }
        .focusedSceneValue(\.sharedPage, bridge.commands)
        .onChange(of: bridge.draft) { _, draft in bridge.commands.ask(.draft, draft) }
        .onChange(of: refreshID) { bridge.reread() }
        .task(id: bridge.ahead) { // The page may still have to read the new version, so one call is not enough.
            while let call = bridge.ahead, !Task.isCancelled { bridge.commands.ask(.select, call); try? await Task.sleep(for: .milliseconds(400)) }
        }
        .onChange(of: visit.call, initial: true) { if let call = visit.takeCall()?.call { bridge.commands.ask(.select, call.json) } }
    }

    private var pages: PageRegistry {
        let pages = PageRegistry()
        pages.register("needs_you") { [projects, bridge] _ in NeedsYouSurface(projects: projects, desk: bridge) }
        return pages
    }
}

extension OwnerInboxLink {
    var call: NeedsYouCall? {
        switch arrival {
        case .requests: .list
        case .filtered(let project, let query): .filtered(project: project?.rawValue, query: query)
        case .tickets: .tickets
        case .row(let target): .row(target.shared)
        case nil: target?.requestTarget.map { .open($0.shared) }
        }
    }
}
