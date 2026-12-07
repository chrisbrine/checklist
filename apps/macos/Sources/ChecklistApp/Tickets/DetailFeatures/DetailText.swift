import AppKit
import ChecklistOwner
import ChecklistStyle
import SwiftUI

public struct DetailText: View {
    private let text: String
    private let role: TextRole
    private let content: DetailRichContent?
    private let openMedia: ((DetailMediaReference) -> Void)?
    private let showsSource: Bool
    @State private var sourceOpen = false

    public init(_ text: String, role: TextRole = .body) {
        self.text = text
        self.role = role
        content = nil
        openMedia = nil
        showsSource = true
    }

    init(note: WatchValue, rawContent: String?, openMedia: @escaping (DetailMediaReference) -> Void) {
        let text = note["body"].string ?? note["text"].string ?? "Note"
        self.text = text
        role = .body
        let value = note["content"]
        content = value == .null ? nil : DetailRichContent(value, text: text, digest: note["content_digest"].string,
                                                          raw: rawContent)
        self.openMedia = openMedia
        showsSource = true
    }

    public init(plain text: String, role: TextRole = .body) {
        self.text = text
        self.role = role
        content = nil
        openMedia = nil
        showsSource = false
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            presentation
            if showsSource { source }
        }
    }

    @ViewBuilder private var presentation: some View {
        if let content, !content.blocks.isEmpty {
            ForEach(content.blocks, id: \.id) { block in
                DetailRichBlock(block: block, role: role, openMedia: openMedia)
            }
        } else {
            if content != nil { Text("Rich view unavailable").foregroundStyle(Color.checklistSecondaryText) }
            DetailMarkdown(text: text, role: role)
        }
    }

    private var source: some View {
        DisclosureGroup("Source", isExpanded: $sourceOpen) {
            if sourceOpen { sourceContent }
        }
        .checklistFont(.caption)
    }

    private var sourceContent: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            sourceText(text, title: "Plain text")
            if let content, let json = content.source {
                sourceText(json, title: content.verified ? "Stored rich JSON" : "Rich JSON")
            }
        }
        .padding(.top, Spacing.small)
    }

    private func sourceText(_ raw: String, title: String) -> some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            HStack {
                Text(title).checklistFont(.captionStrong)
                Spacer()
                Button("Copy", systemImage: "doc.on.doc") {
                    NSPasteboard.general.clearContents()
                    NSPasteboard.general.setString(raw, forType: .string)
                }
                .labelStyle(.iconOnly)
                .help("Copy \(title.lowercased())")
            }
            Text(verbatim: raw)
                .checklistFont(.codeCallout)
                .textSelection(.enabled)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}

private struct DetailRichBlock: View {
    let block: DetailRichContent.Block
    let role: TextRole
    let openMedia: ((DetailMediaReference) -> Void)?

    @ViewBuilder var body: some View {
        switch block.type {
        case "markdown": DetailMarkdown(text: block.fallback, role: role)
        case "table": table
        case "chart": chart
        case "media": media
        case "html": html
        default: unavailable
        }
    }

    @ViewBuilder private var table: some View {
        if let table = DetailTableData(block.value) { DetailTable(data: table) }
        else { unavailable }
    }

    @ViewBuilder private var chart: some View {
        if let chart = DetailChartData(block.value) { DetailChart(data: chart) }
        else { unavailable }
    }

    @ViewBuilder private var media: some View {
        DetailMarkdown(text: block.fallback, role: role)
        if let reference = block.reference, let openMedia {
            Button("Inspect attachment", systemImage: "paperclip") { openMedia(reference) }
        } else {
            Text("Attachment preview unavailable").foregroundStyle(Color.checklistSecondaryText)
        }
    }

    @ViewBuilder private var html: some View {
        if let markup = block.value["html"].string, let css = block.value["css"].string,
           let document = DetailHTMLDocument(markup: markup, css: css) {
            DetailHTML(document: document)
        } else { unavailable }
    }

    private var unavailable: some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            Text("Rich view unavailable").checklistFont(.caption).foregroundStyle(Color.checklistSecondaryText)
            DetailMarkdown(text: block.fallback, role: role)
        }
    }
}

struct DetailTableData {
    let headers: [String]
    let rows: [[String]]
    let caption: String?

    init?(_ value: WatchValue) {
        let columns = value["columns"].array
        let rawRows = value["rows"].array
        guard (1...20).contains(columns.count), case .array = value["rows"], rawRows.count <= 200 else { return nil }
        let headers = columns.compactMap { $0["label"].string }
        let rows = rawRows.map { $0.array.compactMap(\.string) }
        guard headers.count == columns.count, rows.allSatisfy({ $0.count == columns.count }),
              rawRows.allSatisfy({ $0.array.count == columns.count }) else { return nil }
        self.headers = headers
        self.rows = rows
        caption = value["caption"].string
    }
}

private struct DetailTable: View {
    let data: DetailTableData

    var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            if let caption = data.caption { Text(verbatim: caption).checklistFont(.captionStrong) }
            ScrollView(.horizontal) { grid }
        }
        .checklistCard(padding: Spacing.small)
    }

    private var grid: some View {
        Grid(alignment: .leading, horizontalSpacing: Spacing.section, verticalSpacing: Spacing.small) {
            cells(data.headers, header: true)
            Divider()
            ForEach(Array(data.rows.enumerated()), id: \.offset) { _, row in cells(row) }
        }
        .padding(Spacing.small)
    }

    private func cells(_ row: [String], header: Bool = false) -> some View {
        GridRow {
            ForEach(Array(row.enumerated()), id: \.offset) { _, cell in
                Text(verbatim: cell)
                    .checklistFont(header ? .captionStrong : .caption)
                    .textSelection(.enabled)
                    .frame(maxWidth: 250, alignment: .leading)
            }
        }
    }
}
