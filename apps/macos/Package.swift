// swift-tools-version: 6.0
import PackageDescription

// The release binary links this same bridge through apps/desktop/build.rs.
// SwiftPM builds the standalone bridge checks, including the private store.
let package = Package(
    name: "ChecklistMac",
    platforms: [.macOS(.v14)],
    targets: [
        .executableTarget(
            name: "ChecklistBridgeChecks",
            path: ".",
            exclude: [
                "Bundle", "Tests", "scripts", "WebApp",
                "Bridge/mac.rs", "Bridge/pairing.rs", "Bridge/preferences.rs", "Bridge/launch_tests.rs",
                "Bridge/window.js", "Bridge/window.test.mjs", "Bridge/workspace-probe.js",
            ],
            sources: [
                "Bridge", "Sources/ChecklistTransport/PrivateFileStore.swift",
                "Sources/ChecklistQuickCapture/QuickCaptureShortcut.swift",
            ]
        ),
    ]
)
