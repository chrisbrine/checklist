import AppKit
import ChecklistTestViews
import WebKit
import XCTest
@testable import ChecklistTrustedControls

/// Who has the keyboard in a window of the app, and real events for it.
@MainActor
struct Keyboard {
    let window: ReviewWindow
    private var frame: NSWindow { window.window }

    enum Holder: Equatable { case field, button(String), page, nobody, other }

    var holder: Holder {
        switch frame.firstResponder {
        case let text as NSTextView where text.isFieldEditor: .field
        case let button as DecisionButton: .button(button.key)
        case let view as NSView: view === window.page ? .page : .other
        default: .nobody
        }
    }

    func views<View: NSView>(_ kind: View.Type) -> [View] {
        var found: [View] = [], next = [frame.contentView].compactMap { $0 }
        while let view = next.popLast() {
            if let match = view as? View { found.append(match) }
            next += view.subviews
        }
        return found
    }

    var field: NSTextField? { views(NSTextField.self).first { $0.isEditable && !$0.isHidden } }

    /// Puts the cursor behind the text of the field, as a click there does.
    func begin(_ field: NSTextField) throws {
        XCTAssertTrue(frame.makeFirstResponder(field))
        XCTAssertEqual(holder, .field)
        field.currentEditor()?.selectedRange = NSRange(location: field.stringValue.utf16.count, length: 0)
    }

    /// A click as the window gets it: AppKit finds the view under it and gives that the keyboard.
    func click(_ view: NSView, at place: CGPoint) async throws {
        let point = view.convert(place, to: nil)
        for kind in [NSEvent.EventType.leftMouseDown, .leftMouseUp] {
            frame.sendEvent(try XCTUnwrap(NSEvent.mouseEvent(with: kind, location: point, modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime,
                windowNumber: frame.windowNumber, context: nil, eventNumber: 0, clickCount: 1, pressure: 1)))
        }
        try await Task.sleep(for: .milliseconds(400))
    }

    func type(_ text: String) async throws {
        for letter in text.map(String.init) {
            for kind in [NSEvent.EventType.keyDown, .keyUp] {
                frame.sendEvent(try XCTUnwrap(NSEvent.keyEvent(with: kind, location: .zero, modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime,
                    windowNumber: frame.windowNumber, context: nil, characters: letter, charactersIgnoringModifiers: letter, isARepeat: false, keyCode: 9)))
            }
        }
        try await Task.sleep(for: .milliseconds(300))
    }

    /// Tab leads to `view`. The app takes the key from its queue, so it is the current event while the keyboard moves.
    func tab(to view: NSView) throws {
        let key = try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime,
            windowNumber: frame.windowNumber, context: nil, characters: "\t", charactersIgnoringModifiers: "\t", isARepeat: false, keyCode: 48))
        NSApplication.shared.postEvent(key, atStart: true)
        XCTAssertEqual(NSApplication.shared.nextEvent(matching: .keyDown, until: nil, inMode: .default, dequeue: true)?.keyCode, 48)
        XCTAssertTrue(frame.makeFirstResponder(view))
    }

    /// A press in the page, as AppKit hands it on: the page gets the keyboard and the event.
    func press(_ selector: String) async throws {
        let page = try XCTUnwrap(window.page)
        let place = try await page.evaluateJavaScript("(() => { const b = document.querySelector(`\(selector)`).getBoundingClientRect(); return [b.left + Math.min(30, b.width / 2), b.top + b.height / 2]; })()") as? [Double]
        let at = try XCTUnwrap(place), point = page.convert(CGPoint(x: at[0], y: at[1]), to: nil)
        XCTAssertTrue(frame.makeFirstResponder(page))
        for kind in [NSEvent.EventType.leftMouseDown, .leftMouseUp] {
            let event = try XCTUnwrap(NSEvent.mouseEvent(with: kind, location: point, modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime,
                windowNumber: frame.windowNumber, context: nil, eventNumber: 0, clickCount: 1, pressure: 1))
            if kind == .leftMouseDown { page.mouseDown(with: event) } else { page.mouseUp(with: event) }
            try await Task.sleep(for: .milliseconds(40))
        }
        try await Task.sleep(for: .milliseconds(500))
    }

    func scroll(_ distance: Int, x: CGFloat? = nil) async throws {
        let page = try XCTUnwrap(window.page), spot = page.convert(CGPoint(x: x ?? page.bounds.maxX - 60, y: page.bounds.midY), to: nil)
        let top = try XCTUnwrap(NSScreen.screens.first).frame.maxY
        for _ in 0..<12 {
            let wheel = try XCTUnwrap(CGEvent(scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 1, wheel1: Int32(-distance / 12), wheel2: 0, wheel3: 0))
            wheel.location = CGPoint(x: spot.x, y: top - spot.y)
            page.scrollWheel(with: try XCTUnwrap(NSEvent(cgEvent: wheel)))
            try await Task.sleep(for: .milliseconds(16))
        }
        try await Task.sleep(for: .milliseconds(900))
    }

    func text(_ script: String) async throws -> String { try await window.page?.evaluateJavaScript("String(\(script))") as? String ?? "" }
}
