import ChecklistNeedsYou
import ChecklistOwner
import ChecklistPreferences
import ChecklistStyle
import ChecklistTransport
import ChecklistWatchCore
import SwiftUI

package struct NeedsYouPlace: View {
    let watcher: WatchModel
    let inbox: OwnerInboxModel
    let client: ChecklistClient
    let openStorage: (StorageLink) -> Void
    let openTicket: (WatchID) -> Void
    let openProject: (String) -> Void
    @State private var backupAttentionReader = UUID()

    package init(watcher: WatchModel, inbox: OwnerInboxModel, client: ChecklistClient,
                 openStorage: @escaping (StorageLink) -> Void,
                 links: (ticket: (WatchID) -> Void, project: (String) -> Void)) {
        (self.watcher, self.inbox, self.client) = (watcher, inbox, client)
        (self.openStorage, self.openTicket, self.openProject) = (openStorage, links.ticket, links.project)
    }

    package var body: some View {
        VStack(spacing: Spacing.none) {
            StorageBackupAttentionView(client: StorageClient(client, namespace: backupAttentionReader),
                                       refreshID: watcher.storageInvalidationID, open: openStorage)
                .id(ObjectIdentifier(client))
            OwnerInboxView(model: inbox, client: client, visibleProjects: visibleProjects, openTicket: openTicket,
                           openProject: openProject)
                .environment(\.evidencePlayback, .init(image: { AnyView(EvidenceFramePreview(url: $0)) },
                                                        comparison: EvidenceFramePreview.comparison))
        }
    }

    private var visibleProjects: Set<OpaqueID>? {
        watcher.projects.value.map { Set($0.map(\.id.project.opaqueID)) }
    }
}
