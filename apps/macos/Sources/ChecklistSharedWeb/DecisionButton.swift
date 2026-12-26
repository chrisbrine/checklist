import SwiftUI

/// Never use NSButton's target/action, default button or performClick for a decision.
/// Only these AppKit entry points can consume the displayed intent.
final class DecisionButton: NSButton {
    var key = ""
    var primary = false {
        didSet { if primary != oldValue { needsDisplay = true } }
    }

    override func draw(_ dirtyRect: NSRect) {
        guard primary, isEnabled else { super.draw(dirtyRect); return }
        let color = isHighlighted ? NSColor.controlAccentColor.shadow(withLevel: 0.18) : NSColor.controlAccentColor
        (color ?? .controlAccentColor).setFill()
        NSBezierPath(roundedRect: bounds.insetBy(dx: 0, dy: 0.5), xRadius: 6, yRadius: 6).fill()
        let label = NSAttributedString(string: title, attributes: [
            .font: NSFont.systemFont(ofSize: 13, weight: .medium), .foregroundColor: NSColor.white,
        ])
        let size = label.size()
        label.draw(at: NSPoint(x: bounds.midX - size.width / 2, y: bounds.midY - size.height / 2))
    }
    weak var gate: StripGuard?
    var activate: () -> Void = {}
    override var acceptsFirstResponder: Bool { true }
    override var needsPanelToBecomeKey: Bool { false }

    var hit: Bool {
        guard let content = window?.contentView, !bounds.isEmpty, visibleRect.contains(bounds), !isHiddenOrHasHiddenAncestor else { return false }
        let middle = convert(CGPoint(x: bounds.midX, y: bounds.midY), to: content.superview)
        return content.hitTest(middle) === self
    }

    override func becomeFirstResponder() -> Bool {
        gate?.reset()
        return super.becomeFirstResponder()
    }

    override func resignFirstResponder() -> Bool {
        gate?.reset()
        return super.resignFirstResponder()
    }

    override func mouseDown(with event: NSEvent) {
        if key == "title" { gate?.neutral(); return }
        isHighlighted = gate?.down(event, on: self, source: .mouse) == true
    }

    override func mouseUp(with event: NSEvent) {
        isHighlighted = false
        guard key != "title", bounds.contains(convert(event.locationInWindow, from: nil)) else { gate?.reset(); return }
        _ = gate?.up(event, on: self, source: .mouse)
    }

    private func isPress(_ event: NSEvent) -> Bool {
        [36, 49, 76].contains(event.keyCode) && event.modifierFlags.intersection([.command, .control, .option, .shift]).isEmpty
    }

    override func keyDown(with event: NSEvent) {
        guard !event.isARepeat else { gate?.reset(); return }
        if isPress(event) {
            if key != "title" { isHighlighted = gate?.down(event, on: self, source: .key(event.keyCode)) == true }
        } else if event.keyCode == 48 {
            if event.modifierFlags.contains(.shift) { window?.selectPreviousKeyView(self) }
            else { window?.selectNextKeyView(self) }
        } else if event.modifierFlags.intersection([.command, .control, .option]).isEmpty {
            gate?.shortcut(event.charactersIgnoringModifiers?.lowercased() ?? "")
        } else { super.keyDown(with: event) }
    }

    override func keyUp(with event: NSEvent) {
        isHighlighted = false
        if key != "title", isPress(event) { _ = gate?.up(event, on: self, source: .key(event.keyCode)) }
    }

    override func accessibilityPerformPress() -> Bool {
        guard key != "title", let gate else { return false }
        if window?.firstResponder !== self { gate.focus(key); return false }
        guard gate.down(nil, on: self, source: .accessibility) else { gate.refused(); return false }
        return gate.up(nil, on: self, source: .accessibility)
    }
}

struct HostButton: NSViewRepresentable {
    let gate: StripGuard
    let key: String
    let title: String
    var primary = false
    var enabled = true
    var activate: () -> Void = {}

    func makeNSView(context: Context) -> DecisionButton {
        let button = DecisionButton()
        button.bezelStyle = .push
        button.setButtonType(.momentaryPushIn)
        button.focusRingType = .exterior
        button.cell?.lineBreakMode = .byTruncatingTail
        button.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        button.gate = gate
        gate.register(button)
        return button
    }

    func updateNSView(_ button: DecisionButton, context: Context) {
        if button.key != key || button.title != title || button.isEnabled != enabled { gate.reset() }
        (button.key, button.title, button.isEnabled, button.activate) = (key, title, enabled, activate)
        button.setAccessibilityLabel(title)
        button.isBordered = key != "title"
        if key == "title" {
            button.alignment = .left
            button.font = .systemFont(ofSize: 14, weight: .semibold)
            button.setAccessibilityRole(.staticText)
        }
        button.primary = primary
    }
}

struct StripSurface: NSViewRepresentable {
    let gate: StripGuard
    func makeCoordinator() -> StripGuard { gate }
    func makeNSView(context: Context) -> NSView {
        let view = NSView()
        gate.start(view)
        return view
    }
    func updateNSView(_ view: NSView, context: Context) {}
    static func dismantleNSView(_ view: NSView, coordinator: StripGuard) { coordinator.stop() }
}
