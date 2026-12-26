import SwiftUI

/// Opaque ink on the native strip, including when the window has no key focus.
struct StripInk {
    let dark: Bool

    private func color(_ rgb: Int) -> NSColor {
        NSColor(srgbRed: CGFloat(rgb >> 16) / 255, green: CGFloat((rgb >> 8) & 255) / 255,
                blue: CGFloat(rgb & 255) / 255, alpha: 1)
    }

    var title: NSColor { color(dark ? 0xFAFAFC : 0x18191D) }
    var detail: NSColor { color(dark ? 0xD0D1D8 : 0x484950) }
    var warning: NSColor { color(dark ? 0xFFCA86 : 0x8D3900) }
    var suggestion: NSColor { color(dark ? 0xE1C2FF : 0x663492) }
    var link: NSColor { color(dark ? 0xA3D4FF : 0x004E94) }
    var fill: NSColor { color(0x0659AE) }
    var button: NSColor { color(dark ? 0x45454A : 0xFFFFFF) }
    var inactive: NSColor { color(dark ? 0x333336 : 0xE5E5E8) }
}
