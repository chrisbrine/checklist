// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "ChecklistRemoteMac",
    platforms: [.macOS(.v14)],
    products: [.executable(name: "ChecklistApp", targets: ["ChecklistApp"])],
    targets: [
        .target(name: "ChecklistTransferQueue"),
        .target(name: "ChecklistTransport", dependencies: ["ChecklistTransferQueue"], path: "Sources/ChecklistApp/Transport"),
        .target(name: "ChecklistStyle", path: "Sources/ChecklistApp/Style"),
        .target(
            name: "ChecklistEvidence",
            dependencies: ["ChecklistTransport", "ChecklistStyle"],
            path: "Sources/ChecklistApp/Evidence"
        ),
        .target(
            name: "ChecklistOwner",
            dependencies: ["ChecklistTransport", "ChecklistStyle", "ChecklistEvidence"],
            path: "Sources/ChecklistApp",
            exclude: ["App", "Connection", "Agents", "Tickets", "Epics", "ProjectInfo", "NativeHandoff", "Style", "Transport",
                      "Capture", "Overview", "Activity", "Media", "ProjectSettings", "Settings", "Storage", "Evidence"],
            sources: ["NeedsYou", "OwnerActions"]
        ),
        .target(
            name: "ChecklistWatchCore",
            dependencies: ["ChecklistTransport", "ChecklistOwner"],
            path: "Sources/ChecklistApp/Tickets/Model"
        ),
        .target(
            name: "ChecklistCapture",
            dependencies: ["ChecklistTransport", "ChecklistStyle", "ChecklistOwner"],
            path: "Sources/ChecklistApp/Capture"
        ),
        .target(
            name: "ChecklistQuickCapture",
            dependencies: ["ChecklistCapture", "ChecklistStyle"],
            path: "Sources/ChecklistApp/App/QuickCapture"
        ),
        .target(
            name: "ChecklistNativeHandoff",
            dependencies: ["ChecklistWatchCore", "ChecklistOwner", "ChecklistStyle", "ChecklistTransport"],
            path: "Sources/ChecklistApp/NativeHandoff"
        ),
        .target(
            name: "ChecklistGroups",
            dependencies: ["ChecklistWatchCore", "ChecklistOwner", "ChecklistStyle", "ChecklistTransport"],
            path: "Sources/ChecklistApp/Tickets/Groups"
        ),
        .target(
            name: "ChecklistTicketActions",
            dependencies: ["ChecklistWatchCore", "ChecklistOwner", "ChecklistStyle", "ChecklistTransport"],
            path: "Sources/ChecklistApp/Tickets/Actions"
        ),
        .target(
            name: "ChecklistListOptions",
            dependencies: ["ChecklistWatchCore", "ChecklistOwner", "ChecklistStyle", "ChecklistTransport"],
            path: "Sources/ChecklistApp/Tickets/ListOptions"
        ),
        .target(
            name: "ChecklistWorkReview",
            dependencies: ["ChecklistWatchCore", "ChecklistOwner", "ChecklistStyle", "ChecklistTransport"],
            path: "Sources/ChecklistApp/Tickets/WorkReview"
        ),
        .target(
            name: "ChecklistDetailFeatures",
            dependencies: ["ChecklistWatchCore", "ChecklistOwner", "ChecklistStyle", "ChecklistTransport", "ChecklistCapture"],
            path: "Sources/ChecklistApp/Tickets/DetailFeatures"
        ),
        .target(
            name: "ChecklistOverview",
            dependencies: ["ChecklistTransport", "ChecklistStyle", "ChecklistOwner", "ChecklistWatchCore"],
            path: "Sources/ChecklistApp",
            exclude: ["App", "Connection", "Agents", "Tickets", "Epics", "ProjectInfo", "NativeHandoff", "Style", "Transport",
                      "NeedsYou", "OwnerActions", "Evidence", "Capture", "Media", "ProjectSettings", "Settings", "Storage"],
            sources: ["Overview", "Activity"]
        ),
        .target(
            name: "ChecklistProjectSettings",
            dependencies: ["ChecklistOwner", "ChecklistStyle", "ChecklistTransport"],
            path: "Sources/ChecklistApp/ProjectSettings"
        ),
        .target(
            name: "ChecklistPreferences",
            dependencies: ["ChecklistTransport", "ChecklistStyle", "ChecklistOwner"],
            path: "Sources/ChecklistApp",
            exclude: ["Activity", "Agents", "App", "Capture", "Connection", "Epics", "Evidence", "Media",
                      "NativeHandoff", "NeedsYou", "Overview", "OwnerActions", "ProjectInfo", "ProjectSettings",
                      "Style", "Tickets", "Transport"],
            sources: ["Settings", "Storage"]
        ),
        .target(
            name: "ChecklistMedia",
            dependencies: ["ChecklistOwner", "ChecklistStyle", "ChecklistTransport"],
            path: "Sources/ChecklistApp/Media"
        ),
        .executableTarget(
            name: "ChecklistApp",
            dependencies: ["ChecklistTransport", "ChecklistStyle", "ChecklistOwner",
                           "ChecklistWatchCore", "ChecklistCapture", "ChecklistOverview", "ChecklistQuickCapture",
                           "ChecklistNativeHandoff", "ChecklistGroups", "ChecklistTicketActions", "ChecklistListOptions",
                           "ChecklistWorkReview", "ChecklistDetailFeatures", "ChecklistProjectSettings",
                           "ChecklistPreferences", "ChecklistMedia", "ChecklistSharedWeb"],
            path: "Sources/ChecklistApp",
            exclude: ["Transport", "Style", "NeedsYou", "OwnerActions", "Evidence", "Tickets/Model", "Capture", "Overview",
                      "Activity", "App/QuickCapture", "NativeHandoff", "Tickets/Groups", "Tickets/Actions",
                      "Tickets/ListOptions", "Tickets/WorkReview", "Tickets/DetailFeatures",
                      "ProjectSettings", "Settings", "Storage", "Media"]
        ),
        .target(
            name: "ChecklistSharedWeb",
            dependencies: ["ChecklistTransport", "ChecklistEvidence", "ChecklistOwner", "ChecklistProjectSettings",
                           "ChecklistStyle", "ChecklistWatchCore", "ChecklistMedia"]
        ),
        .testTarget(
            name: "ChecklistSharedWebTests",
            dependencies: ["ChecklistApp", "ChecklistSharedWeb", "ChecklistTransferQueue", "ChecklistTransport", "ChecklistTestViews"]
        ),
        .testTarget(
            name: "ChecklistWatchTests",
            dependencies: ["ChecklistApp", "ChecklistTransport", "ChecklistOwner",
                           "ChecklistWatchCore", "ChecklistCapture", "ChecklistOverview", "ChecklistQuickCapture",
                           "ChecklistGroups", "ChecklistTicketActions", "ChecklistListOptions", "ChecklistWorkReview",
                           "ChecklistDetailFeatures"]
        ),
        .testTarget(
            name: "ChecklistTransportTests",
            dependencies: ["ChecklistTransport", "ChecklistSharedWeb"]
        ),
        // One hosted view for the test targets that press and draw real views.
        .target(name: "ChecklistTestViews", path: "Tests/ChecklistTestViews"),
        .testTarget(
            name: "ChecklistOwnerActionsTests",
            dependencies: ["ChecklistApp", "ChecklistTransport", "ChecklistOwner", "ChecklistStyle", "ChecklistMedia", "ChecklistTestViews"],
            resources: [.copy("Fixtures/mixed-draft-publication.json")]
        ),
        .testTarget(
            name: "ChecklistAgentsTests",
            dependencies: ["ChecklistApp", "ChecklistTransport", "ChecklistOwner"]
        ),
        .testTarget(
            name: "ChecklistNativeHandoffTests",
            dependencies: ["ChecklistApp", "ChecklistTransport", "ChecklistOwner",
                           "ChecklistWatchCore", "ChecklistNativeHandoff"]
        ),
        .testTarget(
            name: "ChecklistListOptionsTests",
            dependencies: ["ChecklistListOptions", "ChecklistOwner", "ChecklistTransport"]
        ),
        .testTarget(
            name: "ChecklistProjectSettingsTests",
            dependencies: ["ChecklistProjectSettings", "ChecklistOwner", "ChecklistStyle", "ChecklistTransport"]
        ),
        .testTarget(
            name: "ChecklistStorageSettingsTests",
            dependencies: ["ChecklistPreferences", "ChecklistOwner", "ChecklistTransport", "ChecklistStyle", "ChecklistMedia",
                           "ChecklistTestViews", "ChecklistSharedWeb"]
        ),
    ]
)
