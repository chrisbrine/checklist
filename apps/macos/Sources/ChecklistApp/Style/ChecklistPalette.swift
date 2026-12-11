import AppKit
import SwiftUI

public extension Color {
    /// Informative metadata and hints need normal-text contrast, even at caption sizes.
    /// Opaque shades avoid the extra attenuation of the system secondary/tertiary styles.
    static let checklistSecondaryText = Color(nsColor: NSColor(name: nil) { appearance in
        appearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
            ? NSColor(white: 0.75, alpha: 1)
            : NSColor(white: 0.34, alpha: 1)
    })
    /// The fill and tint accent (prominent buttons draw white titles on it).
    static let checklistAccent = Color(red: 0.03, green: 0.49, blue: 0.52)
    /// The accent for text, icons and thin marks, also the window tint for menu and pop-up titles.
    /// A darker teal in light appearances: the fill accent measures under 4.5:1 on light control fills.
    /// A lighter teal in dark ones, where the fill accent measures 2.96:1 against the window background.
    static let checklistAccentText = Color(nsColor: NSColor(name: nil) { appearance in
        appearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
            ? NSColor(red: 0.27, green: 0.70, blue: 0.73, alpha: 1)
            : NSColor(red: 0.02, green: 0.40, blue: 0.43, alpha: 1)
    })
    static func named(_ name: String) -> Color {
        switch name.lowercased() {
        case "blue": return .blue
        case "purple": return .purple
        case "orange": return .orange
        case "red": return .red
        case "green": return .green
        case "pink": return .pink
        case "gray", "grey": return .gray
        default: return .checklistAccentText
        }
    }
}

public struct StatusPill: View {
    let name: String
    let category: String

    public init(name: String, category: String = "ready") {
        self.name = name
        self.category = category
    }

    public var body: some View {
        HStack(spacing: Spacing.compact) {
            Circle().fill(color).frame(width: 6, height: 6)
            Text(name).checklistFont(.captionEmphasis)
        }
        .padding(.horizontal, Spacing.small).padding(.vertical, Spacing.tight)
        .background(StatusPillColors.tint(category: category).opacity(StatusPillColors.fillOpacity), in: Capsule())
        .foregroundStyle(color)
    }
    var color: Color { StatusPillColors.foreground(category: category) }
}

/// Preserve the status hues while separating readable text from the decorative fill tint.
public enum StatusPillColors {
    static let fillOpacity = 0.11

    public static func foreground(category: String) -> Color {
        let light: (CGFloat, CGFloat, CGFloat), dark: (CGFloat, CGFloat, CGFloat)
        switch category.lowercased() {
        case "active", "in_progress", "working":
            light = (0.02, 0.34, 0.37); dark = (0.40, 0.80, 0.82)
        case "review", "in_review":
            light = (0.43, 0.20, 0.62); dark = (0.79, 0.65, 0.95)
        case "done", "completed":
            light = (0.12, 0.37, 0.18); dark = (0.49, 0.82, 0.53)
        case "parked", "blocked":
            light = (0.51, 0.29, 0.02); dark = (0.98, 0.74, 0.38)
        case "draft", "canceled", "cancelled", "mixed": return Color.checklistSecondaryText
        default:
            light = (0.12, 0.32, 0.64); dark = (0.55, 0.76, 1.00)
        }
        return Color(nsColor: NSColor(name: nil) { appearance in
            let rgb = appearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua ? dark : light
            return NSColor(srgbRed: rgb.0, green: rgb.1, blue: rgb.2, alpha: 1)
        })
    }

    static func tint(category: String) -> Color {
        switch category.lowercased() {
        case "active", "in_progress", "working": return .checklistAccent
        case "review", "in_review": return .purple
        case "done", "completed": return .green
        case "parked", "blocked": return .orange
        case "draft", "canceled", "cancelled", "mixed": return .secondary
        default: return .blue
        }
    }
}
