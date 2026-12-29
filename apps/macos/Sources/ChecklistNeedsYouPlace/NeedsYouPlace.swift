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
    package struct Links {
        package let storage: (StorageLink) -> Void
        package let ticket: (WatchID) -> Void
        package let project: (String) -> Void
        package let media: ((String, String, String?) -> Void)?

        package init(storage: @escaping (StorageLink) -> Void,
                     ticket: @escaping (WatchID) -> Void,
                     project: @escaping (String) -> Void,
                     media: ((String, String, String?) -> Void)? = nil) {
            (self.storage, self.ticket, self.project, self.media) = (storage, ticket, project, media)
        }
    }

    let watcher: WatchModel
    let inbox: OwnerInboxModel
    let client: ChecklistClient
    let visit: NeedsYouVisit
    let events: DesktopEvents?
    let links: Links
    @State private var backupAttentionReader = UUID()
    @State private var showsReceipts = false

    package init(watcher: WatchModel, inbox: OwnerInboxModel, host: (ChecklistClient, NeedsYouVisit, DesktopEvents?),
                 links: Links) {
        (self.watcher, self.inbox, (client, visit, events), self.links) = (watcher, inbox, host, links)
    }

    package var body: some View {
        VStack(spacing: Spacing.none) {
            StorageBackupAttentionView(client: StorageClient(client, namespace: backupAttentionReader),
                                       refreshID: watcher.storageInvalidationID, open: links.storage)
                .id(ObjectIdentifier(client))
            if let notice = visit.notice {
                Text(notice).foregroundStyle(.secondary).padding(.horizontal, Spacing.section)
            }
            if let events, watcher.projects.value?.isEmpty == false {
                SharedNeedsYou(projects: projects, host: (client, events), visit: visit, refreshID: inbox.refreshID,
                               links: .init(ticket: links.ticket, project: links.project, sheet: { _ in showsReceipts = true }))
                    .id(ObjectIdentifier(client))
                    .task(id: visit.turn) { await follow() }
            } else {
                ContentUnavailableView("Needs You is unavailable", systemImage: "tray",
                                       description: Text("Connect to Checklist and make sure you have access to a project."))
            }
        }
        .environment(\.evidencePlayback, .init(image: { AnyView(EvidenceFramePreview(url: $0)) },
                                                comparison: EvidenceFramePreview.comparison))
        .environment(\.requestProjectNames, Dictionary(watcher.projects.value?.map { ($0.id.project.opaqueID, $0.title) } ?? []) { first, _ in first })
        .sheet(isPresented: $showsReceipts) {
            InboxMediaReceipts(model: inbox, client: client, visible: visibleProjects ?? [], openMedia: links.media)
        }
        .sheet(isPresented: Binding(get: { visit.approval != nil }, set: { if !$0 { visit.approval = nil } })) {
            if let approval = visit.approval {
                InboxApproval(target: approval, model: inbox, client: client, visible: visibleProjects ?? [])
                    .id(approval)
            }
        }
    }

    private func follow() async {
        guard let wish = visit.takeWish() else { return }
        switch wish {
        case .count:
            let arrival = await visit.arrival(client, visible: visibleProjects)
            if !Task.isCancelled { visit.lead(to: arrival) }
        case .link(nil):
            visit.lead(to: .list)
            visit.notice = "Open the request from the list."
        case .link(let target?):
            if visibleProjects?.contains(target.project) == true { visit.show(target) }
            else { visit.notice = "This request is no longer available." }
        }
    }

    private var projects: [PageProject] {
        (watcher.projects.value ?? []).map {
            PageProject(id: $0.id.project, name: $0.title, grantGeneration: $0.value["grant_generation"].display)
        }
    }

    private var visibleProjects: Set<OpaqueID>? {
        watcher.projects.value.map { Set($0.map(\.id.project.opaqueID)) }
    }
}

private struct AheadPollKey: Equatable {
    let ahead: String?
    let active: Bool
}

enum NeedsYouAheadPoller {
    static let maxAttempts = 8

    @MainActor
    static func run(
        call: String?,
        isCurrent: @MainActor () -> Bool,
        ask: @MainActor (String) -> Void,
        sleep: (Duration) async throws -> Void = { try await Task.sleep(for: $0) }
    ) async {
        guard let call else { return }
        for attempt in 0..<maxAttempts {
            guard !Task.isCancelled, isCurrent() else { return }
            ask(call)
            guard attempt + 1 < maxAttempts else { return }
            let delayMs = min(400 * (1 << min(attempt, 3)), 3_200)
            do { try await sleep(.milliseconds(delayMs)) } catch { return }
        }
    }
}

/// The shared page with the strip of the app below it. Nothing on the strip comes from the page.
private struct SharedNeedsYou: View {
    let projects: [PageProject]
    let client: ChecklistClient
    let events: DesktopEvents
    let visit: NeedsYouVisit
    let refreshID: UUID
    @Environment(\.pageActive) private var pageActive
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
        .overlay {
            if pageActive {
                Color.clear.frame(width: 0, height: 0).allowsHitTesting(false).accessibilityHidden(true)
                    .focusedSceneValue(\.sharedPage, bridge.commands)
            }
        }
        .onChange(of: bridge.draft) { _, draft in bridge.commands.ask(.draft, draft) }
        .onChange(of: refreshID) { bridge.reread() }
        .task(id: AheadPollKey(ahead: bridge.ahead, active: pageActive)) {
            guard pageActive else { return }
            let call = bridge.ahead
            await NeedsYouAheadPoller.run(
                call: call,
                isCurrent: { pageActive && visit.preference.reason == nil && bridge.ahead == call },
                ask: { bridge.commands.ask(.select, $0) }
            )
        }
        .onChange(of: visit.preference.reason) { before, after in
            if before != nil, after == nil {
                visit.keep(Set(projects.map { PageID($0.id) }))
                visit.retry()
            }
        }
        .onChange(of: visit.activation, initial: true) {
            if visit.preference.reason == nil, let call = visit.takeCall() { bridge.commands.ask(.select, call.json) }
        }
    }

    private var pages: PageRegistry {
        let pages = PageRegistry()
        pages.register("needs_you") { [projects, bridge] _ in NeedsYouSurface(projects: projects, desk: bridge) }
        return pages
    }
}
