// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "ChecklistRemoteMac",
    platforms: [.macOS(.v14)],
    products: [.executable(name: "ChecklistApp", targets: ["ChecklistApp"])],
    targets: [
        .target(name: "ChecklistTransport", path: "Sources/ChecklistApp/Transport"),
        .executableTarget(
            name: "ChecklistApp",
            dependencies: ["ChecklistTransport"],
            path: "Sources/ChecklistApp",
            exclude: ["Transport"]
        ),
        .testTarget(
            name: "ChecklistWatchTests",
            dependencies: ["ChecklistApp", "ChecklistTransport"]
        ),
        .testTarget(
            name: "ChecklistTransportTests",
            dependencies: ["ChecklistTransport"]
        ),
        .testTarget(
            name: "ChecklistOwnerActionsTests",
            dependencies: ["ChecklistApp", "ChecklistTransport"],
            resources: [.copy("Fixtures/mixed-draft-publication.json")]
        ),
        .testTarget(
            name: "ChecklistAgentsTests",
            dependencies: ["ChecklistApp", "ChecklistTransport"]
        ),
        .testTarget(
            name: "ChecklistNativeHandoffTests",
            dependencies: ["ChecklistApp", "ChecklistTransport"]
        ),
    ]
)
