import ChecklistNeedsYou
import ChecklistWatchCore
import SwiftUI

package struct WorkspaceInboxReads: ViewModifier {
    let watcher: WatchModel
    let inbox: OwnerInboxModel

    /// SharedPage owns the list. The Dock and sidebar still need a count in every workspace.
    package init(watcher: WatchModel, inbox: OwnerInboxModel, visit _: NeedsYouVisit?, open _: Bool) {
        (self.watcher, self.inbox) = (watcher, inbox)
    }

    package func body(content: Content) -> some View {
        content
            .task(id: watcher.status) {
                if watcher.status == .current {
                    if inbox.count == nil { inbox.invalidate() }
                } else {
                    inbox.clear()
                }
            }
            .task(id: inbox.refreshID) {
                guard watcher.status == .current, let client = watcher.client else { return }
                try? await inbox.read(using: client)
            }
    }
}
