import AppKit

// Tao owns the application delegate. Keep standard responder-chain commands so
// the focused WKWebView, native preview and save panel handle editing themselves.
@MainActor enum Menu {
    static func install(_ controller: MacWindow) {
        let bar = NSMenu()
        let app = submenu(bar, "Checklist")
        app.addItem(withTitle: "About Checklist", action: #selector(NSApplication.orderFrontStandardAboutPanel(_:)),
                    keyEquivalent: "")
        app.addItem(.separator())
        ownerItem(app, controller, "Settings…", ",", "settings")
        app.addItem(.separator())
        app.addItem(withTitle: "Hide Checklist", action: #selector(NSApplication.hide(_:)), keyEquivalent: "h")
        app.addItem(withTitle: "Quit Checklist", action: #selector(MacWindow.quit), keyEquivalent: "q").target = controller

        let file = submenu(bar, "File")
        let new = file.addItem(withTitle: "New Window", action: #selector(MacWindow.newWindow), keyEquivalent: "n")
        new.target = controller
        new.keyEquivalentModifierMask = [.option, .command]
        file.addItem(withTitle: "Reopen Last Workspace", action: #selector(MacWindow.reopen), keyEquivalent: "").target = controller
        file.addItem(withTitle: "New Ticket…", action: #selector(MacWindow.capture), keyEquivalent: "n").target = controller
        file.addItem(withTitle: "New Ticket from Clipboard…", action: #selector(MacWindow.pasteTicket),
                     keyEquivalent: "").target = controller
        ownerItem(file, controller, "New Project…", "N", "project")
        file.addItem(.separator())
        file.addItem(withTitle: "Close", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")

        let edit = submenu(bar, "Edit")
        edit.addItem(withTitle: "Undo", action: Selector(("undo:")), keyEquivalent: "z")
        edit.addItem(withTitle: "Redo", action: Selector(("redo:")), keyEquivalent: "Z")
        edit.addItem(.separator())
        edit.addItem(withTitle: "Cut", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
        edit.addItem(withTitle: "Copy", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        edit.addItem(withTitle: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        edit.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")

        let navigate = submenu(bar, "Navigate")
        ownerItem(navigate, controller, "Overview", "1", "overview")
        ownerItem(navigate, controller, "Needs You", "2", "inbox")
        ownerItem(navigate, controller, "Switch Project…", "k", "switch")
        ownerItem(navigate, controller, "Find…", "f", "search")

        let window = submenu(bar, "Window")
        window.addItem(withTitle: "Minimize", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
        window.addItem(withTitle: "Zoom", action: #selector(NSWindow.performZoom(_:)), keyEquivalent: "")
        window.addItem(withTitle: "Open Checklist", action: #selector(MacWindow.showWindow), keyEquivalent: "").target = controller
        NSApp.mainMenu = bar
        NSApp.windowsMenu = window
    }

    private static func ownerItem(_ menu: NSMenu, _ controller: MacWindow, _ label: String,
                                  _ key: String, _ command: String) {
        let item = menu.addItem(withTitle: label, action: #selector(MacWindow.ownerAction(_:)), keyEquivalent: key)
        item.target = controller
        item.representedObject = command
    }

    private static func submenu(_ bar: NSMenu, _ title: String) -> NSMenu {
        let menu = NSMenu(title: title)
        bar.addItem(withTitle: title, action: nil, keyEquivalent: "").submenu = menu
        return menu
    }
}
