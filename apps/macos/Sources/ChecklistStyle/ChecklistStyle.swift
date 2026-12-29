import SwiftUI

public enum Spacing {
    public static let none: CGFloat = 0
    public static let tight: CGFloat = 4
    public static let compact: CGFloat = 6
    public static let small: CGFloat = 8
    public static let row: CGFloat = 10
    public static let control: CGFloat = 12
    public static let group: CGFloat = 16
    public static let section: CGFloat = 20
    public static let page: CGFloat = 24
}

public enum Radius {
    public static let medium: CGFloat = 8
    public static let large: CGFloat = 14
}

public enum TextRole {
    case pageTitle, title, sectionTitle
    case body, bodyStrong, callout, caption, captionEmphasis, captionStrong, micro
    case code, codeCaption, codeCallout

    public var size: CGFloat {
        switch self {
        case .pageTitle: 26
        case .title: 22
        case .sectionTitle: 16
        case .body, .bodyStrong: 13
        case .callout, .codeCallout: 12
        case .caption, .captionEmphasis, .captionStrong, .codeCaption: 11
        case .micro, .code: 10
        }
    }

    var weight: Font.Weight {
        switch self {
        case .pageTitle, .title: .bold
        case .sectionTitle, .bodyStrong, .captionStrong: .semibold
        case .captionEmphasis: .medium
        default: .regular
        }
    }

    var design: Font.Design {
        switch self {
        case .code, .codeCaption, .codeCallout: .monospaced
        default: .default
        }
    }
}

public extension EnvironmentValues {
    @Entry var checklistTextScale: CGFloat = 1.0
}

private struct ChecklistFont: ViewModifier {
    @Environment(\.checklistTextScale) private var scale
    let role: TextRole
    func body(content: Content) -> some View {
        content.font(.system(size: role.size * scale, weight: role.weight, design: role.design))
    }
}

public enum Card {
    public static let background = Color.primary.opacity(0.035)
    static let radius = Radius.medium
}

private struct ChecklistCard: ViewModifier {
    let padding: CGFloat
    func body(content: Content) -> some View {
        content.padding(padding).background(Card.background, in: RoundedRectangle(cornerRadius: Card.radius))
    }
}

public extension View {
    func checklistFont(_ role: TextRole) -> some View { modifier(ChecklistFont(role: role)) }
    func checklistCard(padding: CGFloat = Spacing.none) -> some View { modifier(ChecklistCard(padding: padding)) }
}

public enum ChecklistSelection {
    public static let sidebar = Color.checklistAccent.opacity(0.13)
    public static let ticket = Color.checklistAccent.opacity(0.1)
}

public enum ChecklistSymbol {
    public static let brand = "checklist"
    public static let allTickets = "square.grid.2x2"
    public static let needsYou = "flag"
    public static let agents = "person.2"
    public static let triage = "tray.2"
    public static let epics = "folder"
    public static let archived = "archivebox"
}
