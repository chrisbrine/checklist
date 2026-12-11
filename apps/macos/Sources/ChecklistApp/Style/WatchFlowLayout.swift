import SwiftUI

public struct WatchFlowLayout: Layout {
    let horizontalSpacing: CGFloat
    let verticalSpacing: CGFloat

    public init(horizontalSpacing: CGFloat = Spacing.compact, verticalSpacing: CGFloat = Spacing.tight) {
        self.horizontalSpacing = horizontalSpacing
        self.verticalSpacing = verticalSpacing
    }

    public func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let rows = arrange(subviews: subviews, maxWidth: proposal.width ?? .infinity)
        let width = rows.map(\.width).max() ?? 0
        let height = rows.reduce(CGFloat.zero) { $0 + $1.height }
            + CGFloat(max(0, rows.count - 1)) * verticalSpacing
        return CGSize(width: width, height: height)
    }

    public func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        var y = bounds.minY
        for row in arrange(subviews: subviews, maxWidth: bounds.width) {
            var x = bounds.minX
            for item in row.items {
                item.subview.place(at: CGPoint(x: x, y: y), proposal: ProposedViewSize(item.size))
                x += item.size.width + horizontalSpacing
            }
            y += row.height + verticalSpacing
        }
    }

    private func arrange(subviews: Subviews, maxWidth: CGFloat) -> [WatchFlowRow] {
        var rows: [WatchFlowRow] = []
        var current = WatchFlowRow()
        for subview in subviews {
            let size = subview.sizeThatFits(.unspecified)
            let needed = current.items.isEmpty ? size.width : current.width + horizontalSpacing + size.width
            if !current.items.isEmpty && needed > maxWidth {
                rows.append(current)
                current = WatchFlowRow()
            }
            current.append(subview, size: size, spacing: horizontalSpacing)
        }
        if !current.items.isEmpty { rows.append(current) }
        return rows
    }
}

private struct WatchFlowItem {
    let subview: LayoutSubview
    let size: CGSize
}

private struct WatchFlowRow {
    var items: [WatchFlowItem] = []
    var width: CGFloat = 0
    var height: CGFloat = 0

    mutating func append(_ subview: LayoutSubview, size: CGSize, spacing: CGFloat) {
        width = items.isEmpty ? size.width : width + spacing + size.width
        height = max(height, size.height)
        items.append(WatchFlowItem(subview: subview, size: size))
    }
}
