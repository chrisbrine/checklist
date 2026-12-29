import SwiftUI

/// Never use NSButton's target/action, default button or performClick for a decision.
/// Only these AppKit entry points can consume the displayed intent.
package final class DecisionButton: NSButton {
    var key = ""
    /// The title of a strip. It has the keyboard while no button is chosen.
    package var isAtRest: Bool { key == "title" }
    var textScale: CGFloat?
    var wraps = false
    var primary = false {
        didSet { if primary != oldValue { needsDisplay = true } }
    }

    /// SwiftUI writes its own environment into `isEnabled` after an update, also when the strip has just refused.
    /// The control is enabled only when both agree.
    var allowed = true {
        didSet { isEnabled = surrounding }
    }
    private var surrounding = true
    package override var isEnabled: Bool {
        get { super.isEnabled }
        set { surrounding = newValue; super.isEnabled = allowed && newValue }
    }

    package override func draw(_ dirtyRect: NSRect) {
        let ink = StripInk(dark: effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua)
        let heading = key == "title"
        if !heading { drawBezel(ink) }
        let style = NSMutableParagraphStyle()
        style.lineBreakMode = wraps ? .byWordWrapping : .byTruncatingTail
        style.alignment = heading ? .left : .center
        let weight: NSFont.Weight = heading ? .semibold : (isEnabled ? .medium : .regular)
        let face = NSFont.systemFont(ofSize: (heading ? 14 : 13) * (textScale ?? 1), weight: weight)
        let text = NSAttributedString(string: title, attributes: [
            .font: face, .foregroundColor: isEnabled ? (primary ? NSColor.white : ink.title) : ink.inactiveText,
            .paragraphStyle: style,
        ])
        let limit = CGSize(width: max(1, bounds.width - 14), height: .greatestFiniteMagnitude)
        let height = ceil(wraps ? text.boundingRect(with: limit, options: [.usesLineFragmentOrigin, .usesFontLeading]).height : text.size().height)
        let box = NSRect(x: bounds.minX, y: floor(bounds.midY - height / 2), width: bounds.width, height: height)
        text.draw(in: box.insetBy(dx: heading ? 0 : 7, dy: 0))
    }

    private func drawBezel(_ ink: StripInk) {
        let path = NSBezierPath(roundedRect: bounds.insetBy(dx: 0.5, dy: 0.5), xRadius: 6, yRadius: 6)
        let fill = isEnabled ? (primary ? ink.fill : ink.button) : ink.inactive
        (isHighlighted ? fill.shadow(withLevel: 0.12) ?? fill : fill).setFill()
        path.fill()
        if !isEnabled {
            path.setLineDash([4, 3], count: 2, phase: 0)
            ink.detail.withAlphaComponent(0.38).setStroke()
            path.stroke()
        } else if !primary {
            ink.detail.withAlphaComponent(0.42).setStroke()
            path.stroke()
        }
    }

    weak var gate: StripGuard?
    var activate: () -> Void = {}
    package override var acceptsFirstResponder: Bool { true }
    package override var needsPanelToBecomeKey: Bool { false }

    var hit: Bool {
        guard let content = window?.contentView, !bounds.isEmpty, visibleRect.contains(bounds), !isHiddenOrHasHiddenAncestor else { return false }
        let middle = convert(CGPoint(x: bounds.midX, y: bounds.midY), to: content.superview)
        return content.hitTest(middle) === self
    }

    package override func becomeFirstResponder() -> Bool {
        gate?.reset()
        return super.becomeFirstResponder()
    }

    package override func resignFirstResponder() -> Bool {
        gate?.reset()
        return super.resignFirstResponder()
    }

    package override func mouseDown(with event: NSEvent) {
        if key == "title" { gate?.neutral(); return }
        isHighlighted = gate?.down(event, on: self, source: .mouse) == true
    }

    package override func mouseUp(with event: NSEvent) {
        isHighlighted = false
        guard key != "title", bounds.contains(convert(event.locationInWindow, from: nil)) else { gate?.reset(); return }
        _ = gate?.up(event, on: self, source: .mouse)
    }

    private func isPress(_ event: NSEvent) -> Bool {
        [36, 49, 76].contains(event.keyCode) && event.modifierFlags.intersection([.command, .control, .option, .shift]).isEmpty
    }

    package override func keyDown(with event: NSEvent) {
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

    package override func keyUp(with event: NSEvent) {
        isHighlighted = false
        if key != "title", isPress(event) { _ = gate?.up(event, on: self, source: .key(event.keyCode)) }
    }

    package override func accessibilityPerformPress() -> Bool {
        guard key != "title", let gate else { return false }
        if window?.firstResponder !== self { gate.focus(key); return false }
        guard gate.down(nil, on: self, source: .accessibility) else { gate.refused(); return false }
        return gate.up(nil, on: self, source: .accessibility)
    }
}

package struct HostButton: NSViewRepresentable {
    let gate: StripGuard
    let key: String
    let title: String
    var primary = false
    var enabled = true
    var help = ""
    private var textScale: CGFloat?
    private var wraps = false
    private var spoken: String?

    package func label(_ accessibility: String, scale: CGFloat, wrap: Bool = false) -> Self {
        var copy = self
        (copy.textScale, copy.wraps, copy.spoken) = (scale, wrap, accessibility)
        return copy
    }
    var activate: () -> Void = {}

    package init(gate: StripGuard, key: String, title: String, style: (primary: Bool, enabled: Bool) = (false, true),
                 activate: @escaping () -> Void) {
        (self.gate, self.key, self.title) = (gate, key, title)
        (self.primary, self.enabled, self.activate) = (style.primary, style.enabled, activate)
    }

    package init(gate: StripGuard, key: String, title: String, help: String) {
        (self.gate, self.key, self.title, self.help) = (gate, key, title, help)
    }

    package func makeNSView(context: Context) -> DecisionButton {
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

    package func sizeThatFits(_ proposal: ProposedViewSize, nsView: DecisionButton, context: Context) -> CGSize? {
        if wraps, let width = proposal.width, let height = proposal.height {
            return .init(width: width, height: height)
        }
        if let textScale {
            let font = NSFont.systemFont(ofSize: 13 * textScale, weight: .medium)
            let size = (title as NSString).size(withAttributes: [.font: font])
            return .init(width: min(proposal.width ?? .infinity, ceil(size.width) + 22),
                         height: max(26, ceil(size.height) + 8))
        }
        let size = nsView.intrinsicContentSize
        let limit = key == "title" ? proposal.width ?? size.width : min(360, proposal.width ?? 360)
        return CGSize(width: min(size.width + 8, max(0, limit)), height: max(size.height, 24))
    }

    package func updateNSView(_ button: DecisionButton, context: Context) {
        if button.key != key || button.title != title || button.allowed != enabled { gate.reset() }
        (button.key, button.title, button.allowed, button.activate) = (key, title, enabled, activate)
        (button.textScale, button.wraps) = (textScale, wraps)
        button.setAccessibilityLabel(spoken ?? title)
        button.needsDisplay = true
        button.setAccessibilityHelp(help.isEmpty ? title : help)
        button.toolTip = help.isEmpty ? nil : help
        button.isBordered = key != "title"
        if key == "title" {
            button.alignment = .left
            button.font = .systemFont(ofSize: 14, weight: .semibold)
            button.setAccessibilityRole(.staticText)
        }
        button.primary = primary
    }
}

private final class StripHostView: NSView {
    weak var gate: StripGuard?
    override func viewDidMoveToWindow() { super.viewDidMoveToWindow(); gate?.wake() }
    override func viewDidHide() { super.viewDidHide(); gate?.wake() }
    override func viewDidUnhide() { super.viewDidUnhide(); gate?.wake() }
}

package struct StripSurface: NSViewRepresentable {
    package init(gate: StripGuard) { self.gate = gate }
    let gate: StripGuard
    package func makeCoordinator() -> StripGuard { gate }
    package func makeNSView(context: Context) -> NSView {
        let view = StripHostView()
        view.gate = gate
        gate.start(view)
        return view
    }
    package func updateNSView(_ view: NSView, context: Context) { gate.wake() }
    package static func dismantleNSView(_ view: NSView, coordinator: StripGuard) {
        if coordinator.surface === view { coordinator.stop() }
    }
}
