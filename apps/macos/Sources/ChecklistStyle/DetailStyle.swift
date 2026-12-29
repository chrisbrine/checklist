import SwiftUI

@MainActor
public func heading(_ title: String) -> some View {
    Text(title).checklistFont(.title).accessibilityAddTraits(.isHeader)
}

@MainActor
public func section<Content: View>(_ title: String, @ViewBuilder _ content: () -> Content) -> some View {
    VStack(alignment: .leading, spacing: Spacing.small) {
        Text(title).checklistFont(.sectionTitle).accessibilityAddTraits(.isHeader)
        content()
    }
    .frame(maxWidth: .infinity, alignment: .leading)
}
