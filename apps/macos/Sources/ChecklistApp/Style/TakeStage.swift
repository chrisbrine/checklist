import SwiftUI

/// The pictures of a card, which of them are watched, and the rate that the item states.
package struct TakeSet {
    let main: [TakePiece]
    let others: [TakePiece]
    let seen: Set<AnyHashable>
    let playback: Playback
    let see: (AnyHashable) -> Void

    /// Takes loop by themselves, at the rate that the item states. Other videos have sound and controls, and wait for Play.
    package enum Playback: Equatable { case loop(framesPerSecond: Double?), player }

    package init(main: [TakePiece], others: [TakePiece], seen: Set<AnyHashable>, playback: Playback, see: @escaping (AnyHashable) -> Void) {
        (self.main, self.others, self.seen) = (main, others, seen)
        (self.playback, self.see) = (playback, see)
    }

    var hasPlayer: Bool { playback == .player }
    var framesPerSecond: Double? { if case .loop(let rate) = playback { rate } else { nil } }
}

/// The pictures of one card at one size, with their decision beside or below them. The card fits the visible part of the page:
/// the pictures shrink before the decision leaves the screen, so a whole picture can always be in view.
package struct TakeStage<Panel: View>: View {
    private static var small: CGSize { CGSize(width: 112, height: 84) }

    private let page: TakePage
    private let set: TakeSet
    @Binding private var missing: String?
    private let panel: Panel

    @Environment(\.checklistTextScale) private var scale
    @State private var clock = TakeClock()
    @State private var players = TakePlayers()
    @State private var loads: [AnyHashable: Loaded] = [:]
    @State private var sizes: [AnyHashable: CGSize] = [:]
    @State private var stills: Set<AnyHashable> = []
    @State private var watches: [AnyHashable: TakeWatch] = [:]
    @State private var tries = 0
    /// The owner's own play or pause of this card, until the page's button changes them all.
    @State private var plays: Bool?
    @State private var panelHeight: CGFloat = 0

    package init(page: TakePage, set: TakeSet, missing: Binding<String?>, @ViewBuilder panel: () -> Panel) {
        (self.page, self.set) = (page, set)
        _missing = missing
        self.panel = panel()
    }

    package var body: some View {
        let plan = TakePlan(room: page.room, pictures: set.main.count, panelHeight: panelHeight, scale: scale,
                            inOneRow: set.main.allSatisfy { $0.gap != nil || $0.kind == .image })
        let layout = plan.beside ? AnyLayout(HStackLayout(alignment: .top, spacing: TakePlan.gap))
            : AnyLayout(VStackLayout(alignment: .leading, spacing: Spacing.small))
        layout {
            pictures(plan)
            decision(plan)
        }
        .onChange(of: reason, initial: true) { _, reason in missing = reason }
        .onChange(of: page.paused) { _, isPaused in
            plays = nil
            if isPaused { players.pause() }
        }
    }

    private func pictures(_ plan: TakePlan) -> some View {
        let drawn = set.main.filter { $0.gap == nil }
        // Without any picture a place needs only room for its words.
        let box = drawn.isEmpty ? CGSize(width: plan.side, height: Self.small.height) : plan.box(drawn.map { sizes[$0.id] })
        return LazyVGrid(columns: Array(repeating: GridItem(.fixed(plan.side), spacing: TakePlan.gap, alignment: .top), count: plan.columns),
                         alignment: .leading, spacing: Spacing.small) {
            ForEach(set.main) { picture($0, box: box, in: plan.limit) }
        }.fixedSize()
    }

    private func decision(_ plan: TakePlan) -> some View {
        let around = plan.beside ? AnyLayout(VStackLayout(alignment: .leading, spacing: Spacing.small))
            : AnyLayout(HStackLayout(alignment: .top, spacing: TakePlan.gap))
        return around {
            VStack(alignment: .leading, spacing: Spacing.small) { panel }.frame(maxWidth: .infinity, alignment: .leading)
            ForEach(set.others) { picture($0, box: Self.small, in: Self.small) }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { panelHeight = $0 }
    }

    private var isPaused: Bool { !(plays ?? !page.paused) }

    private func picture(_ piece: TakePiece, box: CGSize, in limit: CGSize) -> some View {
        VStack(alignment: .leading, spacing: Spacing.tight) {
            if let gap = piece.gap { words(gap.text).frame(width: box.width).frame(minHeight: box.height).background(Card.background) }
            else { screen(piece, limit: limit).frame(width: box.width, height: box.height).background(Card.background) }
            HStack(spacing: Spacing.small) {
                Text(piece.label).checklistFont(.captionStrong).lineLimit(1).help(piece.name)
                if piece.id == set.main.first(where: { $0.gap == nil })?.id, loaded(piece)?.issue == nil, set.main.contains(where: moves) { playButton }
            }
        }
        .task(id: Load(piece: piece.id, attempt: tries, visit: page.visit)) { await load(piece) }
    }

    /// An image can be an animation. That is known once it is open.
    private func moves(_ piece: TakePiece) -> Bool {
        piece.gap == nil && (piece.kind == .movie || (sizes[piece.id] != nil && !stills.contains(piece.id)))
    }

    @ViewBuilder private var playButton: some View {
        if videos.isEmpty {
            Button(isPaused ? "Play" : "Pause") { plays = isPaused }.buttonStyle(.link).checklistFont(.caption)
        } else {
            Button(players.isPlaying ? "Pause" : "Play") { players.isPlaying ? players.pause() : players.play() }
                .buttonStyle(.link).checklistFont(.caption).disabled(!areReady)
        }
    }

    private var videos: [TakePiece] { self.set.hasPlayer ? set.main.filter { $0.gap == nil && $0.kind == .movie } : [] }
    /// The videos start together, so Play waits for all of them that can play.
    private var areReady: Bool { videos.allSatisfy { players[$0.id] != nil || loaded($0)?.issue != nil } && videos.contains { players[$0.id] != nil } }

    @ViewBuilder private func screen(_ piece: TakePiece, limit: CGSize) -> some View {
        if let issue = loaded(piece)?.issue {
            fault(issue, of: piece)
        } else if let url = loaded(piece)?.url, set.hasPlayer, piece.kind == .movie {
            let size = TakePlan.fit(sizes[piece.id] ?? limit, in: limit)
            TakePlayer(url: url, id: piece.id, players: players, muted: piece.id != videos.first?.id, sized: { sizes[piece.id] = $0 },
                       changed: { follow(piece, isPlaying: $0) }, failed: { fail(piece, $0) })
                .frame(width: size.width, height: size.height)
                .accessibilityElement(children: .contain).accessibilityLabel("\(piece.label), \(piece.name)")
        } else if let url = loaded(piece)?.url {
            let size = TakePlan.fit(sizes[piece.id] ?? limit, in: limit)
            TakePicture(url: url, clock: clock, framesPerSecond: piece.kind == .movie ? set.framesPerSecond : nil, paused: isPaused,
                        watched: set.seen.contains(piece.id),
                        sized: { size, isStill in
                            if isStill { stills.insert(piece.id) }
                            sizes[piece.id] = size
                        }, watch: { watches[piece.id] = $0 },
                        finished: { set.see(piece.id) }, failed: { fail(piece, $0) })
                .frame(width: size.width, height: size.height)
                .overlay { if (watches[piece.id] ?? .loading) == .loading { ProgressView().controlSize(.small) } }
                .accessibilityElement().accessibilityAddTraits(.isImage)
                .accessibilityLabel("\(piece.label)\(isPaused && piece.kind == .movie ? ", paused" : ""), \(piece.name)")
        } else { ProgressView("Loading…").controlSize(.small) }
    }

    /// A video that played counts.
    private func follow(_ piece: TakePiece, isPlaying: Bool) {
        watches[piece.id] = isPlaying ? .running : .paused
        if isPlaying { set.see(piece.id) }
    }

    private func fault(_ issue: TakeIssue, of piece: TakePiece) -> some View {
        VStack(spacing: Spacing.small) {
            Text(issue.text).checklistFont(.caption).multilineTextAlignment(.center)
            if issue.canRetry { Button("Retry") { retry(piece) } }
        }.padding(Spacing.small)
    }

    private func words(_ text: String) -> some View {
        Text(text).checklistFont(.caption).multilineTextAlignment(.center).fixedSize(horizontal: false, vertical: true).padding(Spacing.small)
    }

    private struct Load: Hashable {
        let piece: AnyHashable
        let attempt, visit: Int
    }

    /// The verified copy or the fault of one visit of the page. Closing the page removes the copies.
    private struct Loaded {
        let visit: Int
        var url: URL?
        var issue: TakeIssue?
    }

    private func loaded(_ piece: TakePiece) -> Loaded? { loads[piece.id].flatMap { $0.visit == page.visit ? $0 : nil } }

    private func load(_ piece: TakePiece) async {
        guard piece.gap == nil, loaded(piece) == nil else { return }
        let visit = page.visit
        do { loads[piece.id] = .init(visit: visit, url: try await page.file(for: piece)) }
        catch { if !Task.isCancelled { fail(piece, error) } }
    }

    private func fail(_ piece: TakePiece, _ error: any Error) {
        guard !(error is CancellationError) else { return }
        loads[piece.id] = .init(visit: page.visit, issue: TakeIssue(error, describe: page.describe))
        page.forget(piece)
    }

    private func retry(_ piece: TakePiece) {
        loads[piece.id] = nil
        watches[piece.id] = nil
        tries += 1
    }

    private func task(for piece: TakePiece) -> String {
        guard piece.kind == .movie else { return "look at “\(piece.label)” for a second" }
        return set.hasPlayer ? "watch “\(piece.label)”" : "watch one full loop of “\(piece.label)”"
    }

    /// What the first picture that still counts is waiting for, in plain words.
    private var reason: String? {
        guard let piece = (set.main + set.others).first(where: { !set.seen.contains($0.id) && $0.canBeSeen }) else { return nil }
        if let step = piece.gap?.step { return "“\(piece.label)” has no picture here. \(step)" }
        let task = task(for: piece)
        if let issue = loaded(piece)?.issue {
            return issue.canRetry ? "“\(piece.label)” did not load. Press Retry." : "“\(piece.label)” cannot play here. Open it with Closer look."
        }
        return switch watches[piece.id] ?? .loading {
        case .loading: "“\(piece.label)” is loading."
        case .paused: "Playback is paused. Press Play, then \(task)."
        case .partly: "Scroll until the whole picture is in view, then \(task)."
        case .inactive: "Click this window, then \(task)."
        case .running, .watched: task.prefix(1).uppercased() + task.dropFirst() + "."
        }
    }
}

/// Where the pictures and the decision go, from the visible part of the page.
struct TakePlan {
    static let gap: CGFloat = 12
    static let padding: CGFloat = 8
    private static let largest: CGFloat = 512
    private static let wanted: CGFloat = 400
    private static let smallest: CGFloat = 200
    /// Still pictures stand side by side down to this width, because the owner compares them at one glance.
    private static let narrowest: CGFloat = 180

    let beside: Bool
    let columns: Int
    /// The width of each picture's place.
    let side: CGFloat
    let limit: CGSize

    init(room: CGSize, pictures: Int, panelHeight: CGFloat, scale: CGFloat, inOneRow: Bool = false) {
        let width = max(room.width - 2 * Self.padding, 120), all = CGFloat(pictures)
        let fits = inOneRow && (width - (all - 1) * Self.gap) / all >= Self.narrowest
        self.columns = fits ? max(pictures, 1) : min(max(pictures, 1), 2)
        let columns = CGFloat(self.columns), gaps = (columns - 1) * Self.gap, panel = 270 * scale
        let left = (width - panel - Self.gap - gaps) / columns
        beside = left >= Self.wanted
        let widest = min(Self.largest, beside ? left : (width - gaps) / columns)
        // The title line, the labels and the spaces around them.
        let chrome = 36 + 32 * scale
        let height = room.height - chrome - (beside ? 0 : panelHeight)
        let whole = max(room.height - Self.padding, 60)
        let tallest = min(max(height, Self.smallest), whole)
        side = min(widest, max(tallest, Self.smallest))
        limit = CGSize(width: side, height: tallest)
    }

    /// One size for all pictures, so that they compare.
    func box(_ sizes: [CGSize?]) -> CGSize {
        let fitted = sizes.compactMap { $0 }.map { Self.fit($0, in: limit) }
        let empty = CGSize(width: side, height: min(side, limit.height))
        guard !fitted.isEmpty else { return empty }
        return CGSize(width: side, height: sizes.contains(nil) ? empty.height : fitted.map(\.height).max() ?? empty.height)
    }

    static func fit(_ size: CGSize, in limit: CGSize) -> CGSize {
        guard size.width > 0, size.height > 0 else { return limit }
        let factor = min(limit.width / size.width, limit.height / size.height)
        return CGSize(width: (size.width * factor).rounded(.down), height: (size.height * factor).rounded(.down))
    }
}
