import AVKit
import SwiftUI

package struct MediaPlayback: View {
    private let urls: [URL]
    private let limit: MediaPlaybackBudget.Limit
    @State private var players: [AVPlayer] = []
    @State private var playing = false
    @State private var loading = true
    @State private var issue: String?
    @State private var refresh = UUID()

    package init(urls: [URL], limit: MediaPlaybackBudget.Limit = MediaPlaybackBudget.comparison) {
        self.urls = urls
        self.limit = limit
    }

    package static func comparison(_ urls: [URL]) -> AnyView? {
        guard urls.count == 2, urls.allSatisfy({ MediaPlaybackBudget.kind($0) != nil }) else { return nil }
        return AnyView(Self(urls: urls))
    }

    package var body: some View {
        VStack(alignment: .leading, spacing: Spacing.control) {
            if loading { ProgressView("Checking playback…").controlSize(.small) }
            if let issue { MediaError(message: issue) }
            playerGrid
            controls
        }
        .task(id: refresh) { await load() }
        .onReceive(NotificationCenter.default.publisher(for: AVPlayerItem.didPlayToEndTimeNotification)) { _ in
            if playing, players.allSatisfy(Self.ended) { playing = false }
        }
        .onDisappear(perform: unload)
    }

    private var controls: some View {
        HStack {
            if players.isEmpty {
                Button("Load playback") { refresh = UUID() }.disabled(loading)
            } else {
                Button(playing ? "Pause all" : "Play together", action: playOrPause)
                Button("Restart", action: restart)
                Button("Unload", action: unload)
            }
        }
    }

    private var playerGrid: some View {
        LazyVGrid(columns: [GridItem(.adaptive(minimum: 285))]) {
            ForEach(Array(players.indices), id: \.self) { index in player(index) }
        }
    }

    private func player(_ index: Int) -> some View {
        VStack {
            VideoPlayer(player: players[index]).frame(height: 190)
            Button(urls[index].lastPathComponent, systemImage: "arrow.up.forward.app") {
                NSWorkspace.shared.open(urls[index])
            }.buttonStyle(.link).help("Open verified original")
        }
    }

    private func load() async {
        guard urls.count <= limit.takes else { issue = MediaPlaybackBudget.Refusal.capacity.localizedDescription; return }
        loading = true
        issue = nil
        defer { loading = false }
        do {
            var prepared: [MediaPlaybackBudget.Take] = []
            for url in urls { prepared.append(try await MediaPlaybackBudget.prepare(url, limit: limit)) }
            try Task.checkCancellation()
            try await admit(prepared)
        } catch is CancellationError {} catch { issue = error.localizedDescription }
    }

    private func admit(_ takes: [MediaPlaybackBudget.Take]) async throws {
        guard takes.reduce(0, { $0 + $1.bytes }) <= limit.aggregateBytes,
              limit.takes == 2 || takes.reduce(0, { $0 + $1.pixels }) <= limit.pixels else {
            throw MediaPlaybackBudget.Refusal.capacity
        }
        var ready: [AVPlayer] = []
        for take in takes { ready.append(try await Self.player(take)) }
        players = ready
    }

    /// A start at one host time raises an exception while the player waits by itself, and also before the player is ready.
    /// The button would swallow it and do nothing at all.
    static func player(_ take: MediaPlaybackBudget.Take) async throws -> AVPlayer {
        let item = AVPlayerItem(asset: take.asset), player = AVPlayer(playerItem: item)
        player.automaticallyWaitsToMinimizeStalling = false
        while player.status == .unknown || item.status == .unknown { try await Task.sleep(for: .milliseconds(20)) }
        guard player.status == .readyToPlay, item.status == .readyToPlay else { throw item.error ?? player.error ?? CocoaError(.fileReadCorruptFile) }
        return player
    }

    static func ended(_ player: AVPlayer) -> Bool {
        guard let item = player.currentItem else { return true }
        return item.duration.isNumeric && player.currentTime() >= item.duration
    }

    private func playOrPause() {
        if playing { players.forEach { $0.pause() } }
        else {
            let start = CMClockGetTime(CMClockGetHostTimeClock()) + CMTime(seconds: 0.15, preferredTimescale: 600)
            let position = players.allSatisfy(Self.ended) ? .zero : players.first?.currentTime() ?? .zero
            players.forEach { $0.setRate(1, time: position, atHostTime: start) }
        }
        playing.toggle()
    }

    private func restart() {
        players.forEach { player in player.pause(); player.seek(to: .zero) }
        playing = false
    }

    private func unload() {
        players.forEach { player in player.pause(); player.replaceCurrentItem(with: nil) }
        players = []
        playing = false
    }
}
