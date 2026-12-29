package enum WorkspaceTextScale {
    package static func adjusted(_ scale: Double, by step: Double = 0) -> Double {
        guard scale.isFinite else { return 1 }
        return min(1.8, max(0.8, ((scale + step) * 10).rounded() / 10))
    }
}
