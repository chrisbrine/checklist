import SwiftUI

/// Opaque ink on the native strip, including when the window has no key focus.
package struct StripInk {
    let dark: Bool
    package init(dark: Bool) { self.dark = dark }

    private func color(_ rgb: Int) -> NSColor {
        NSColor(srgbRed: CGFloat(rgb >> 16) / 255, green: CGFloat((rgb >> 8) & 255) / 255,
                blue: CGFloat(rgb & 255) / 255, alpha: 1)
    }

    package var title: NSColor { color(dark ? 0xFAFAFC : 0x18191D) }
    package var detail: NSColor { color(dark ? 0xD0D1D8 : 0x484950) }
    package var warning: NSColor { color(dark ? 0xFFCA86 : 0x8D3900) }
    package var suggestion: NSColor { color(dark ? 0xE1C2FF : 0x663492) }
    package var link: NSColor { color(dark ? 0xA3D4FF : 0x004E94) }
    package var fill: NSColor { color(0x0659AE) }
    package var button: NSColor { color(dark ? 0x45454A : 0xFFFFFF) }
    package var inactive: NSColor { color(dark ? 0x222226 : 0xF7F7F9) }
    package var inactiveText: NSColor { color(dark ? 0xA6A8B3 : 0x595A63) }
}
