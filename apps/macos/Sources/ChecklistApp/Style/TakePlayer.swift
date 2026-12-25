import AVKit
import SwiftUI

/// The videos of one card. They start only on a press, together and from the same place, and one card plays at a time.
@MainActor @Observable final class TakePlayers {
    @ObservationIgnored private static weak var last: TakePlayers?
    private var players: [AnyHashable: AVPlayer] = [:]
    /// Whether any video runs, also when the owner used the controls of a single one.
    private(set) var isPlaying = false

    subscript(_ id: AnyHashable) -> AVPlayer? { players[id] }

    func add(_ player: AVPlayer, for id: AnyHashable) { players[id] = player }

    /// A video that leaves the screen stops for good. It waits for a new press when it comes back.
    func remove(_ id: AnyHashable) {
        let player = players.removeValue(forKey: id)
        player?.pause()
        player?.replaceCurrentItem(with: nil)
        settle()
    }

    func play() {
        let all = Array(players.values)
        guard !all.isEmpty else { return }
        takeOver()
        isPlaying = true
        let start = CMClockGetTime(CMClockGetHostTimeClock()) + CMTime(seconds: 0.15, preferredTimescale: 600)
        let place = all.allSatisfy(MediaPlayback.ended) ? .zero : all.map { $0.currentTime() }.max() ?? .zero
        all.forEach { $0.setRate(1, time: place, atHostTime: start) }
    }

    func pause() {
        players.values.forEach { $0.pause() }
        isPlaying = false
    }

    /// What a video says about itself. It can follow a press late, so it never starts or stops another video of the card.
    func hear(_ status: AVPlayer.TimeControlStatus) {
        if status == .playing, players.values.contains(where: { $0.rate != 0 }) {
            takeOver()
            isPlaying = true
        } else { settle() }
    }

    private func settle() { if !players.values.contains(where: { $0.rate != 0 }) { isPlaying = false } }

    private func takeOver() {
        if Self.last !== self { Self.last?.pause() }
        Self.last = self
    }
}

/// A video of its own length, with sound and the system's controls.
struct TakePlayer: View {
    let url: URL
    let id: AnyHashable
    let players: TakePlayers
    /// Only one video of a card has sound at the start.
    let muted: Bool
    let sized: (CGSize) -> Void
    let changed: (Bool) -> Void
    let failed: (any Error) -> Void

    var body: some View {
        Group {
            if let player = players[id] {
                VideoPlayer(player: player)
                    .onReceive(player.publisher(for: \.timeControlStatus).receive(on: DispatchQueue.main), perform: tell)
            } else { ProgressView().controlSize(.small) }
        }
        .task(id: url) { await open() }
        .onDisappear { players.remove(id) }
    }

    private func tell(_ status: AVPlayer.TimeControlStatus) {
        guard status != .waitingToPlayAtSpecifiedRate else { return }
        players.hear(status)
        changed(status == .playing)
    }

    private func open() async {
        do {
            let ready = try await MediaPlayback.player(MediaPlaybackBudget.prepare(url, limit: MediaPlaybackBudget.comparison))
            try Task.checkCancellation()
            ready.isMuted = muted
            if let size = ready.currentItem?.presentationSize { sized(size) }
            players.add(ready, for: id)
        } catch { if !Task.isCancelled { failed(error) } }
    }
}
