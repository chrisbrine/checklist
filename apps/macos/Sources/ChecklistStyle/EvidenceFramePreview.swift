import ImageIO
import SwiftUI
import UniformTypeIdentifiers

public struct EvidenceFramePreview: View {
    private let url: URL
    @State private var source: CGImageSource?
    @State private var sprite: CGImage?
    @State private var renderedFrame: CGImage?
    @State private var index = 0
    @State private var playing = false
    @State private var usesGrid = false
    @State private var columns = 4
    @State private var rows = 1
    @State private var framesPerSecond = 8

    private struct RenderKey: Equatable {
        let index: Int
        let usesGrid: Bool
        let columns: Int
        let rows: Int
        let hasSource: Bool
    }

    private var renderKey: RenderKey {
        RenderKey(index: index, usesGrid: usesGrid, columns: columns, rows: rows, hasSource: source != nil)
    }

    public init(url: URL) { self.url = url }

    public static func comparison(_ urls: [URL]) -> AnyView? {
        guard urls.count == 2, urls.allSatisfy({
            UTType(filenameExtension: $0.pathExtension)?.conforms(to: .image) == true
        }) else { return nil }
        return AnyView(HStack(alignment: .top, spacing: Spacing.group) {
            ForEach(urls, id: \.self) { EvidenceFramePreview(url: $0) }
        })
    }

    public var body: some View {
        VStack(alignment: .leading, spacing: Spacing.small) {
            preview
            Toggle("Sprite sheet", isOn: $usesGrid)
            if usesGrid { gridControls }
            if frameCount > 1 { playbackControls }
        }
        .onAppear {
            source = CGImageSourceCreateWithURL(url as CFURL, nil)
            updateRenderedFrame()
        }
        .onChange(of: usesGrid) { _, grid in
            resetPlayback()
            sprite = grid ? source.flatMap { CGImageSourceCreateImageAtIndex($0, 0, nil) } : nil
            updateRenderedFrame()
        }
        .onChange(of: columns) { _, _ in resetPlayback() }
        .onChange(of: rows) { _, _ in resetPlayback() }
        .onChange(of: renderKey) { _, _ in updateRenderedFrame() }
        .task(id: playing) { await play() }
        .onDisappear {
            resetPlayback()
            renderedFrame = nil
            sprite = nil
            source = nil
        }
    }

    @ViewBuilder private var preview: some View {
        if let frame = renderedFrame {
            Image(decorative: frame, scale: 1)
                .resizable().interpolation(usesGrid ? .none : .high).scaledToFit()
                .frame(maxWidth: .infinity, maxHeight: 360)
                .accessibilityLabel("Image frame \(index + 1)")
        } else {
            ContentUnavailableView("Frame unavailable", systemImage: "photo")
        }
    }

    private var gridControls: some View {
        VStack(alignment: .leading) {
            HStack {
                Stepper("Columns · \(columns)", value: $columns, in: 1...32)
                Stepper("Rows · \(rows)", value: $rows, in: 1...32)
                Stepper("Frames per second · \(framesPerSecond)", value: $framesPerSecond, in: 1...60)
            }
            if frameCount == 0 {
                Text("Choose a grid that divides the image into whole pixels.").foregroundStyle(.secondary)
            }
        }
    }

    private var playbackControls: some View {
        VStack(alignment: .leading) {
            HStack {
                Button(playing ? "Pause" : "Play") { playing.toggle() }
                Button("Previous frame", systemImage: "backward.frame") { step(-1) }.labelStyle(.iconOnly)
                Button("Next frame", systemImage: "forward.frame") { step(1) }.labelStyle(.iconOnly)
                Text("Frame \(index + 1) / \(frameCount)").monospacedDigit()
            }
            Slider(value: Binding(get: { Double(index) }, set: { playing = false; index = Int($0) }),
                   in: 0...Double(frameCount - 1), step: 1).accessibilityLabel("Image frame")
        }
    }

    private var frameCount: Int {
        guard usesGrid else { return source.map(CGImageSourceGetCount) ?? 0 }
        guard let sprite, sprite.width.isMultiple(of: columns), sprite.height.isMultiple(of: rows) else { return 0 }
        return columns * rows
    }

    private func updateRenderedFrame() {
        guard let source, index < frameCount else {
            renderedFrame = usesGrid ? sprite : nil
            return
        }
        if let sprite, usesGrid {
            let width = sprite.width / columns
            let height = sprite.height / rows
            renderedFrame = sprite.cropping(to: CGRect(x: index % columns * width, y: index / columns * height,
                                                       width: width, height: height))
            return
        }
        renderedFrame = CGImageSourceCreateThumbnailAtIndex(source, index, [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceThumbnailMaxPixelSize: 960,
            kCGImageSourceCreateThumbnailWithTransform: true,
        ] as CFDictionary)
    }

    private func step(_ offset: Int) {
        playing = false
        let count = max(frameCount, 1)
        index = (index + count + offset) % count
    }

    private func resetPlayback() {
        playing = false
        index = 0
    }

    private func play() async {
        guard playing else { return }
        do {
            while !Task.isCancelled {
                try await Task.sleep(for: .seconds(frameDuration))
                try Task.checkCancellation()
                index = (index + 1) % max(frameCount, 1)
            }
        } catch is CancellationError { return }
        catch { playing = false }
    }

    private var frameDuration: Double {
        if usesGrid { return 1 / Double(framesPerSecond) }
        return source.map { Self.delay(of: $0, at: index) } ?? 0.125
    }

    nonisolated static func delay(of source: CGImageSource, at index: Int) -> Double {
        guard let properties = CGImageSourceCopyPropertiesAtIndex(source, index, nil) as? [CFString: Any] else { return 0.125 }
        for format in [kCGImagePropertyGIFDictionary, kCGImagePropertyPNGDictionary] {
            guard let values = properties[format] as? [CFString: Any] else { continue }
            let delay = values[kCGImagePropertyGIFUnclampedDelayTime] ?? values[kCGImagePropertyAPNGUnclampedDelayTime]
            if let seconds = delay as? Double, seconds.isFinite, seconds >= 0.02 { return seconds }
        }
        return 0.125
    }
}
