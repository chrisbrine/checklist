import AVFoundation
import XCTest
@testable import ChecklistStyle

/// CL-876: the videos of a card start and stop as one, whatever each of them says about itself later.
@MainActor
final class TakePlayersTests: XCTestCase {
    private var files: [URL] = []

    override func tearDown() async throws { files.forEach { try? FileManager.default.removeItem(at: $0) } }

    private func card() async throws -> (TakePlayers, [AVPlayer]) {
        let card = TakePlayers()
        var players: [AVPlayer] = []
        for place in 0..<2 {
            let url = FileManager.default.temporaryDirectory.appendingPathComponent("player-\(UUID().uuidString).mp4")
            try await PageClip.movie(place).write(to: url)
            files.append(url)
            let player = try await MediaPlayback.player(MediaPlaybackBudget.prepare(url, limit: MediaPlaybackBudget.comparison))
            card.add(player, for: place)
            players.append(player)
        }
        return (card, players)
    }

    func testOnePressStartsAllFromOnePlaceAndPauseStopsThemForGood() async throws {
        let (card, players) = try await card()
        await players[1].seek(to: CMTime(seconds: 0.4, preferredTimescale: 600), toleranceBefore: .zero, toleranceAfter: .zero)
        card.play()
        XCTAssertTrue(card.isPlaying)
        try await Task.sleep(for: .milliseconds(350))
        let places = players.map { $0.currentTime().seconds }
        XCTAssertEqual(places[0], places[1], accuracy: 0.07, "The videos run apart")
        XCTAssertGreaterThan(places[0], 0.4)
        card.pause()
        // The reports of the players come late and in any order.
        card.hear(.playing)
        card.hear(.paused)
        for _ in 0..<12 {
            XCTAssertTrue(players.allSatisfy { $0.rate == 0 } && !card.isPlaying, "Pause started a video again")
            try await Task.sleep(for: .milliseconds(25))
        }
    }

    func testAnEndedCardStartsFromTheBeginningAndOneVideoCanStopAlone() async throws {
        let (card, players) = try await card()
        for player in players { await player.seek(to: CMTime(seconds: 1, preferredTimescale: 600), toleranceBefore: .zero, toleranceAfter: .zero) }
        XCTAssertTrue(players.allSatisfy(MediaPlayback.ended))
        card.play()
        try await Task.sleep(for: .milliseconds(300))
        XCTAssertTrue(players.allSatisfy { $0.currentTime().seconds < 0.5 }, "\(players.map { $0.currentTime().seconds })")
        players[0].pause()
        card.hear(.paused)
        XCTAssertTrue(card.isPlaying && players[1].rate != 0, "One video stopped the other")
        players[1].pause()
        card.hear(.paused)
        XCTAssertFalse(card.isPlaying)
    }

    func testOnlyOneCardPlaysAndALeavingVideoStops() async throws {
        let (first, others) = try await card(), (second, players) = try await card()
        first.play()
        second.play()
        XCTAssertTrue(others.allSatisfy { $0.rate == 0 } && !first.isPlaying, "Two cards have sound at once")
        second.remove(0)
        XCTAssertTrue(second.isPlaying && players[0].rate == 0)
        second.remove(1)
        XCTAssertTrue(!second.isPlaying && players[1].rate == 0)
        second.play()
        XCTAssertFalse(second.isPlaying, "An empty card cannot play")
    }
}
