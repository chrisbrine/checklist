import Charts
import ChecklistOwner
import ChecklistStyle
import SwiftUI

struct DetailChartData {
    let kind: Kind
    let points: [Point]
    let x: String
    let y: String
    let caption: String?

    enum Kind: String { case bar, line, scatter }

    struct Point: Identifiable {
        let id: Int
        let label: String
        let xLabel: String
        let x: Double
        let y: Double
    }

    init?(_ value: WatchValue) {
        guard let rawKind = value["chart_kind"].string, let kind = Kind(rawValue: rawKind),
              let x = value["x_label"].string, let y = value["y_label"].string else { return nil }
        let series = value["series"].array
        let total = series.reduce(0) { $0 + $1["points"].array.count }
        guard (1...20).contains(series.count), (1...1_000).contains(total),
              let points = Self.read(series, kind: kind), points.count == total else { return nil }
        self.kind = kind
        self.points = points
        self.x = Self.axis(x, value["x_unit"].string)
        self.y = Self.axis(y, value["y_unit"].string)
        caption = value["caption"].string
    }

    private static func axis(_ label: String, _ unit: String?) -> String {
        guard let unit, !unit.isEmpty else { return label }
        return "\(label) (\(unit))"
    }

    private static func read(_ series: [WatchValue], kind: Kind) -> [Point]? {
        var points: [Point] = []
        for item in series {
            guard let label = item["label"].string, !label.isEmpty else { return nil }
            for value in item["points"].array {
                guard let point = point(value, kind: kind, label: label, id: points.count) else { return nil }
                points.append(point)
            }
        }
        return points
    }

    private static func point(_ value: WatchValue, kind: Kind, label: String, id: Int) -> Point? {
        guard let y = value["y"].finiteNumber else { return nil }
        if kind == .bar, let x = value["x"].string {
            return Point(id: id, label: label, xLabel: x, x: 0, y: y)
        }
        guard kind != .bar, let x = value["x"].finiteNumber else { return nil }
        return Point(id: id, label: label, xLabel: String(x), x: x, y: y)
    }
}

struct DetailChart: View {
    let data: DetailChartData

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            if let caption = data.caption { Text(verbatim: caption).checklistFont(.captionStrong) }
            Chart(data.points) { point in mark(point) }
                .chartXAxisLabel(data.x)
                .chartYAxisLabel(data.y)
                .frame(height: 220)
        }
        .checklistCard(padding: Spacing.control)
    }

    @ChartContentBuilder private func mark(_ point: DetailChartData.Point) -> some ChartContent {
        switch data.kind {
        case .bar:
            BarMark(x: .value(data.x, point.xLabel), y: .value(data.y, point.y))
                .foregroundStyle(by: .value("Series", point.label))
                .position(by: .value("Series", point.label))
        case .line:
            LineMark(x: .value(data.x, point.x), y: .value(data.y, point.y))
                .foregroundStyle(by: .value("Series", point.label))
        case .scatter:
            PointMark(x: .value(data.x, point.x), y: .value(data.y, point.y))
                .foregroundStyle(by: .value("Series", point.label))
        }
    }
}
