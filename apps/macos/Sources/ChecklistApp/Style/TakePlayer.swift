import AVKit
import SwiftUI

/// A video of its own length, with sound and the system's controls. It starts only when the owner presses Play.
struct TakePlayer: View {
    let url: URL
    let playing: Bool
    /// Only the first video of a card has sound at the start.
    let muted: Bool
    let sized: (CGSize) -> Void
    let changed: (Bool) -> Void
    let failed: (any Error) -> Void

    @State private var player: AVPlayer?

    var body: some View {
        Group {
            if let player {
                VideoPlayer(player: player)
                    .onReceive(player.publisher(for: \.timeControlStatus).receive(on: DispatchQueue.main), perform: tell)
            } else { ProgressView().controlSize(.small) }
        }
        .task(id: url) { await open() }
        .onChange(of: playing) { apply() }
        .onDisappear {
            player?.pause()
            player?.replaceCurrentItem(with: nil)
            player = nil
        }
    }

    private func tell(_ status: AVPlayer.TimeControlStatus) {
        if status != .waitingToPlayAtSpecifiedRate { changed(status == .playing) }
    }

    private func open() async {
        do {
            let ready = try await MediaPlayback.player(MediaPlaybackBudget.prepare(url, limit: MediaPlaybackBudget.comparison))
            try Task.checkCancellation()
            ready.isMuted = muted
            if let size = ready.currentItem?.presentationSize { sized(size) }
            player = ready
            apply()
        } catch { if !Task.isCancelled { failed(error) } }
    }

    private func apply() {
        guard let player else { return }
        guard playing else { return player.pause() }
        if MediaPlayback.ended(player) { player.seek(to: .zero) }
        player.play()
    }
}
