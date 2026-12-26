import Quartz
import SwiftUI
import XCTest

/// Hosts a view in a window that never opens. Tests draw it or use it through its accessibility elements.
@MainActor
package final class HostedView {
    private let window: NSWindow
    private let host: NSView
    private static var sheets = Set<ObjectIdentifier>()

    package init(_ content: some View, size: CGSize = CGSize(width: 900, height: 700), mode: ColorScheme = .light) {
        _ = NSApplication.shared
        let host = NSHostingView(rootView: AnyView(content.frame(width: size.width, height: size.height, alignment: .topLeading)))
        host.frame = CGRect(origin: .zero, size: size)
        self.host = host
        window = NSWindow(contentRect: host.frame, styleMask: [.borderless], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.appearance = NSAppearance(named: mode == .light ? .aqua : .darkAqua)
        window.contentView = host
        host.layoutSubtreeIfNeeded()
    }

    private init(_ window: NSWindow, _ host: NSView) { (self.window, self.host) = (window, host) }

    /// Reads and presses the views of a window that the test made itself, and closes itself.
    package convenience init(of window: NSWindow) throws { self.init(window, try XCTUnwrap(window.contentView)) }

    /// The sheet that a press has just opened. Like its parent it never appears on the screen, but it can be pressed.
    package func openedSheet() async throws -> HostedView {
        for _ in 0..<150 {
            for window in NSApplication.shared.windows where window.className.contains("SheetPresentationWindow") {
                if let content = window.contentView, Self.sheets.insert(ObjectIdentifier(window)).inserted { return HostedView(window, content) }
            }
            try await Task.sleep(for: .milliseconds(20))
        }
        throw CocoaError(.featureUnsupported)
    }

    package var width: CGFloat { host.bounds.width }

    /// What SwiftUI does with a `Window` scene that the owner closes and opens again: the views keep their state.
    package func leave() { window.contentView = NSView() }
    package func comeBack() {
        window.contentView = host
        host.layoutSubtreeIfNeeded()
    }

    package func close() {
        Self.publishElements(false)
        window.close()
        window.contentView = nil
    }

    package func image() throws -> CGImage {
        host.layoutSubtreeIfNeeded()
        let bitmap = try XCTUnwrap(host.bitmapImageRepForCachingDisplay(in: host.bounds))
        host.cacheDisplay(in: host.bounds, to: bitmap)
        let pixels = try XCTUnwrap(bitmap.cgImage)
        let scale = CGFloat(pixels.width) / host.bounds.width
        let renderer = ImageRenderer(content: Image(decorative: pixels, scale: scale).frame(width: host.bounds.width,
                                                                                          height: host.bounds.height))
        renderer.scale = 1
        return try XCTUnwrap(renderer.cgImage)
    }

    /// The views of one kind that are in the window now.
    package func views<View: NSView>(_ kind: View.Type) -> [View] {
        var found: [View] = [], next: [NSView] = [host]
        while let view = next.popLast() {
            if let view = view as? View { found.append(view) }
            next += view.subviews
        }
        return found.sorted { $0.convert(NSPoint.zero, to: nil).y > $1.convert(NSPoint.zero, to: nil).y }
    }

    /// Where a view is on the page. The top is 0.
    package func place(_ view: NSView) -> CGRect {
        let frame = view.convert(view.bounds, to: host)
        return host.isFlipped ? frame : CGRect(x: frame.minX, y: host.bounds.height - frame.maxY, width: frame.width, height: frame.height)
    }

    /// The labels and values of every element, so a failure shows what the view offered.
    package var texts: [String] {
        elements.flatMap { element in
            ["accessibilityLabel", "accessibilityValue", "accessibilityTitle"].compactMap { Self.value($0, of: element) as? String }
        }
    }

    /// The verified file that a Quick Look preview shows now.
    package var previewFile: URL? {
        var next: [NSView] = [host]
        while let view = next.popLast() {
            if let preview = view as? QLPreviewView { return preview.previewItem?.previewItemURL }
            next += view.subviews
        }
        return nil
    }

    package func shows(_ text: String) -> Bool { texts.contains(text) }

    package func isEnabled(_ button: String) -> Bool { find(button).map { Self.flag("isAccessibilityEnabled", of: $0) } ?? false }

    package func isSelected(_ button: String) -> Bool { find(button).map { Self.flag("isAccessibilitySelected", of: $0) } ?? false }

    /// What VoiceOver reads after the button's name.
    package func value(of button: String) -> String? { find(button).flatMap { Self.value("accessibilityValue", of: $0) as? String } }

    /// The caller waits for the effect. A segmented control reports no success although it switches.
    package func press(_ button: String) async throws {
        try await wait("an enabled “\(button)” button") { isEnabled(button) }
        _ = Self.flag("accessibilityPerformPress", of: try XCTUnwrap(find(button)))
    }

    /// Presses every button of this name, one after another. After each press one more `mark` must stand there.
    package func pressEach(_ button: String, until mark: String) async throws {
        try await wait("an enabled “\(button)” button") { isEnabled(button) }
        for place in named(button).indices {
            _ = Self.flag("accessibilityPerformPress", of: named(button)[place])
            try await wait("“\(mark)” number \(place + 1)") { places(of: mark) > place }
        }
    }

    private func places(of mark: String) -> Int {
        elements.count { element in ["accessibilityLabel", "accessibilityValue"].contains { Self.value($0, of: element) as? String == mark } }
    }

    /// Presses a button as it stands now, or nothing when it is gone or disabled.
    package func pressNow(_ button: String) {
        if isEnabled(button), let found = find(button) { _ = Self.flag("accessibilityPerformPress", of: found) }
    }

    /// Picks an item of the pop-up menu that shows `current`. The menu never opens, so nothing appears on the screen.
    package func pick(_ item: String, from current: String) async throws {
        let open = NSSelectorFromString("_popUpMenuRelativeToRect:inView:width:flags:selectedItemIndexProvider:")
        let method = try XCTUnwrap(class_getInstanceMethod(NSMenu.self, open), "AppKit opens its menus in another way")
        let choose: @convention(block) (NSMenu) -> Bool = { menu in
            MainActor.assumeIsolated { menu.performActionForItem(at: menu.indexOfItem(withTitle: item)) }
            return true
        }
        let original = method_setImplementation(method, imp_implementationWithBlock(choose))
        defer { method_setImplementation(method, original) }
        try await wait("a menu that shows “\(current)”") { menu(showing: current) != nil }
        _ = Self.flag("accessibilityPerformPress", of: try XCTUnwrap(menu(showing: current)))
        try await wait("“\(item)” in the menu") { menu(showing: item) != nil }
    }

    private func menu(showing value: String) -> NSObject? {
        elements.first { element in
            Self.value("accessibilityRole", of: element) as? String == NSAccessibility.Role.popUpButton.rawValue &&
                Self.value("accessibilityValue", of: element) as? String == value && Self.flag("isAccessibilityEnabled", of: element)
        }
    }

    package func wait(_ state: String, until done: () -> Bool, file: StaticString = #filePath, line: UInt = #line) async throws {
        Self.publishElements(true)
        let deadline = ContinuousClock.now + .seconds(6)
        host.layoutSubtreeIfNeeded()
        while !done() {
            guard ContinuousClock.now < deadline else {
                XCTFail("Timed out waiting for \(state). The view shows \(texts)", file: file, line: line)
                throw CancellationError()
            }
            try await Task.sleep(for: .milliseconds(20))
            host.layoutSubtreeIfNeeded()
        }
    }

    /// SwiftUI builds its accessibility elements only while an assistive client asks for them.
    private static func publishElements(_ on: Bool) {
        NSApplication.shared.perform(NSSelectorFromString("accessibilitySetValue:forAttribute:"),
                                     with: NSNumber(value: on), with: "AXEnhancedUserInterface" as NSString)
    }

    private func find(_ button: String) -> NSObject? { named(button).first }

    private func named(_ button: String) -> [NSObject] {
        let roles = [NSAccessibility.Role.button, .link, .radioButton].map(\.rawValue)
        return elements.filter { element in
            (Self.value("accessibilityRole", of: element) as? String).map(roles.contains) == true &&
                ["accessibilityLabel", "accessibilityTitle"].contains { Self.value($0, of: element) as? String == button }
        }
    }

    private var elements: [NSObject] {
        var found: [NSObject] = []
        var next: [NSObject] = [host]
        while let element = next.popLast(), found.count < 2_000 {
            found.append(element)
            next += (Self.value("accessibilityChildren", of: element) as? [NSObject] ?? []).reversed()
        }
        return found
    }

    private static func value(_ name: String, of element: NSObject) -> Any? {
        let selector = NSSelectorFromString(name)
        return element.responds(to: selector) ? element.perform(selector)?.takeUnretainedValue() : nil
    }

    private static func flag(_ name: String, of element: NSObject) -> Bool {
        let selector = NSSelectorFromString(name)
        guard element.responds(to: selector) else { return false }
        typealias Read = @convention(c) (NSObject, Selector) -> Bool
        return unsafeBitCast(element.method(for: selector), to: Read.self)(element, selector)
    }
}
