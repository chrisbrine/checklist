import AppKit
import ChecklistNeedsYou

/// The entry in the Dock menu, with the number of the badge.
@MainActor
package final class NeedsYouDock: NSObject {
    private let count: () -> Int
    private let open: () -> Void

    package init(count: @escaping () -> Int, open: @escaping () -> Void) { (self.count, self.open) = (count, open) }

    package var menu: NSMenu {
        let menu = NSMenu(), waiting = count()
        let title = waiting > 0 ? "Needs You (\(waiting > 99 ? "99+" : String(waiting)))" : "Needs You"
        menu.addItem(withTitle: title, action: #selector(choose), keyEquivalent: "").target = self
        return menu
    }

    /// Without a window the Dock icon opens what waits. False when nothing does.
    package func openWaiting() -> Bool {
        guard count() > 0 else { return false }
        open()
        return true
    }

    @objc private func choose() { open() }
}

/// Quitting asks about unsaved answers first, and then about captures.
@MainActor
package enum AnswerQuit {
    private static var isAsking = false

    package static func ask(_ app: NSApplication, then next: @escaping () -> NSApplication.TerminateReply) -> NSApplication.TerminateReply {
        guard !isAsking else { return .terminateLater }
        isAsking = true
        Task {
            let saved = await RequestDesk.confirmQuit()
            isAsking = false
            let reply = saved ? next() : .terminateCancel
            if reply != .terminateLater { app.reply(toApplicationShouldTerminate: reply == .terminateNow) }
        }
        return .terminateLater
    }
}
