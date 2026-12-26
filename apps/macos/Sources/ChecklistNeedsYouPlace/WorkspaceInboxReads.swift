import ChecklistNeedsYou
import ChecklistWatchCore
import SwiftUI

package struct WorkspaceInboxReads: ViewModifier {
    let watcher: WatchModel
    let inbox: OwnerInboxModel
    let open: Bool

    /// The native list is read only while it is on the screen. The count is read always.
    package init(watcher: WatchModel, inbox: OwnerInboxModel, visit: NeedsYouVisit?, open: Bool) {
        (self.watcher, self.inbox, self.open) = (watcher, inbox, open && visit?.preference.shared != true)
    }

    package func body(content: Content) -> some View {
        content
            .onChange(of: open, initial: true) { _, open in inbox.setOpen(open) }
            .task(id: watcher.status) {
                if watcher.status == .current {
                    inbox.setOpen(open)
                    if inbox.count == nil { inbox.invalidate() }
                } else {
                    inbox.clear()
                }
            }
            .task(id: inbox.refreshID) {
                guard watcher.status == .current, let client = watcher.client else { return }
                try? await inbox.read(using: client)
            }
            .onDisappear { inbox.setOpen(false) }
    }
}
