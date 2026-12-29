// swift-tools-version: 6.0
import PackageDescription

let panelBase: [Target.Dependency] = [
    "ChecklistTicketPanels", "ChecklistTicketIntents", "ChecklistTrustedControls", "ChecklistStyle",
    "ChecklistTransport", "ChecklistOwner", "ChecklistWatchCore", "ChecklistEvidence",
]
let panelTestBase: [Target.Dependency] = [
    "ChecklistTicketPanels", "ChecklistTicketIntents", "ChecklistTrustedControls",
    "ChecklistTransport", "ChecklistOwner", "ChecklistWatchCore", "ChecklistTestFixtures", "ChecklistTestViews",
]
let adminBase: [Target.Dependency] = ["ChecklistWorkspaceAdminHost", "ChecklistOwner", "ChecklistTransport"]
let adminTestBase: [Target.Dependency] = adminBase + ["ChecklistTestFixtures"]

let package = Package(
    name: "ChecklistRemoteMac",
    platforms: [.macOS(.v14)],
    products: [.executable(name: "ChecklistApp", targets: ["ChecklistApp"])],
    targets: [
        .target(name: "ChecklistTransferQueue"),
        .target(name: "ChecklistTrustedControls"),
        .target(name: "ChecklistFileReferences", dependencies: ["ChecklistTransport", "ChecklistOwner"]),
        .target(
            name: "ChecklistNeedsYou",
            dependencies: ["ChecklistTrustedControls", "ChecklistFileReferences", "ChecklistOwner",
                           "ChecklistEvidence", "ChecklistStyle", "ChecklistTransport", "ChecklistWatchCore"],
            path: "Sources/ChecklistApp",
            exclude: ["App", "Connection", "Agents", "Tickets", "NativeHandoff", "Style", "Transport",
                      "Capture", "Overview", "Media", "ProjectSettings", "Settings", "Storage", "Evidence",
                      "NeedsYou/MediaCardRules.swift", "NeedsYou/MediaDecisionCard.swift", "NeedsYou/MediaDecisionForm.swift",
                      "NeedsYou/OwnerInspectionView.swift", "NeedsYou/OwnerMediaView.swift",
                      "NeedsYou/OwnerNoteView.swift", "OwnerActions/MediaAction.swift",
                      "OwnerActions/MediaCardState.swift", "OwnerActions/MediaDecisionHistory.swift",
                      "OwnerActions/MediaDeskPort.swift", "OwnerActions/MediaPublication.swift",
                      "OwnerActions/MediaRoundDesk.swift", "OwnerActions/MediaWorkspaceBridge.swift",
                      "OwnerActions/OwnerAction.swift", "OwnerActions/OwnerNote.swift",
                      "OwnerActions/OwnerNoteCompanion.swift", "OwnerActions/WatchTypes.swift"],
            sources: ["NeedsYou", "OwnerActions/RequestAction.swift"]
        ),
        .target(name: "ChecklistNeedsYouPlace", dependencies: [
            "ChecklistNeedsYou", "ChecklistFileReferences", "ChecklistEvidence", "ChecklistOwner",
            "ChecklistPreferences", "ChecklistSharedNeedsYou", "ChecklistSharedWeb", "ChecklistStyle",
            "ChecklistTransport", "ChecklistWatchCore",
        ]),
        // The page alone. It gets values and a desk protocol, never the client.
        .target(name: "ChecklistSharedNeedsYou", dependencies: ["ChecklistSharedWeb"]),
        .target(name: "ChecklistWorkspaceAdminHost", dependencies: ["ChecklistSharedWeb", "ChecklistTransport"]),
        .target(name: "ChecklistWorkspaceProjectAdmin", dependencies: adminBase + ["ChecklistProjectSettings"]),
        .target(name: "ChecklistWorkspaceStorageAdmin", dependencies: adminBase + ["ChecklistPreferences", "ChecklistWatchCore"]),
        .target(name: "ChecklistWorkspaceMediaIntake", dependencies: adminBase + ["ChecklistMedia"]),
        .target(name: "ChecklistWorkspaceMediaLifecycle", dependencies: adminBase + ["ChecklistMedia"]),
        // Trusted project rule confirmation and settings handoff.
        .target(
            name: "ChecklistWorkspaceSettings",
            dependencies: ["ChecklistWatchCore", "ChecklistStyle",
                           "ChecklistProjectSettings", "ChecklistOwner", "ChecklistTransport"]
        ),
        // Shared Agents & Activity surfaces alone (NO WebKit, NO signing/owner/transport modules!).
        .target(name: "ChecklistWorkspacePeople", dependencies: ["ChecklistSharedWeb"]),
        // Shared Overview & Project Info surfaces alone (NO WebKit, NO signing/owner/transport modules!).
        .target(name: "ChecklistWorkspaceSummary", dependencies: ["ChecklistSharedWeb"]),
        // Workspace page registry and typed desk bridge.
        .target(
            name: "ChecklistWorkspacePages",
            dependencies: ["ChecklistSharedWeb", "ChecklistWorkspacePeople", "ChecklistWorkspaceSummary",
                           "ChecklistWorkspaceSettings", "ChecklistOverview", "ChecklistOwner",
                           "ChecklistStyle", "ChecklistTransport", "ChecklistWatchCore", "ChecklistPreferences",
                           "ChecklistWorkspaceAdminHost", "ChecklistWorkspaceProjectAdmin", "ChecklistWorkspaceStorageAdmin",
                           "ChecklistWorkspaceMediaIntake", "ChecklistWorkspaceMediaLifecycle"]
        ),
        .target(name: "ChecklistTransport", dependencies: ["ChecklistTransferQueue"], path: "Sources/ChecklistApp/Transport"),
        .target(name: "ChecklistStyle", path: "Sources/ChecklistApp/Style"),
        .target(name: "ChecklistIntegrations", dependencies: ["ChecklistStyle"]),
        .target(name: "ChecklistEvidence", dependencies: ["ChecklistTransport", "ChecklistStyle"], path: "Sources/ChecklistApp/Evidence"),
        .target(
            name: "ChecklistOwner",
            dependencies: ["ChecklistTransport", "ChecklistStyle", "ChecklistEvidence"],
            path: "Sources/ChecklistApp",
            exclude: ["App", "Connection", "Agents", "Tickets", "NativeHandoff", "Style", "Transport",
                      "Capture", "Overview", "Media", "ProjectSettings", "Settings", "Storage", "Evidence",
                      "OwnerActions/RequestAction.swift", "NeedsYou/OwnerApprovalView.swift",
                      "NeedsYou/Requests"],
            sources: ["NeedsYou", "OwnerActions"]
        ),
        .target(name: "ChecklistWatchCore", dependencies: ["ChecklistTransport", "ChecklistOwner", "ChecklistIntegrations"], path: "Sources/ChecklistApp/Tickets/Model"),
        .target(name: "ChecklistCapture", dependencies: ["ChecklistFileReferences", "ChecklistTransport", "ChecklistStyle", "ChecklistOwner", "ChecklistTrustedControls"], path: "Sources/ChecklistApp/Capture"),
        .target(name: "ChecklistQuickCapture", dependencies: ["ChecklistCapture", "ChecklistStyle"], path: "Sources/ChecklistApp/App/QuickCapture"),
        .target(
            name: "ChecklistNativeHandoff",
            dependencies: ["ChecklistWatchCore", "ChecklistOwner", "ChecklistStyle", "ChecklistTransport", "ChecklistOverview", "ChecklistTrustedControls"],
            path: "Sources/ChecklistApp",
            exclude: ["App", "Connection", "Tickets", "Style", "Transport", "NeedsYou", "OwnerActions",
                      "Evidence", "Capture", "Overview", "Media", "ProjectSettings", "Settings", "Storage",
                      "Agents/AgentNote.swift", "Agents/AgentNoteView.swift", "Agents/AgentReads.swift",
                      "Agents/SharedAgentSheet.swift"],
            sources: ["NativeHandoff", "Agents/T3Ticket.swift", "Agents/T3TicketActions.swift"]
        ),
        .target(name: "ChecklistGroups", dependencies: ["ChecklistWatchCore", "ChecklistOwner", "ChecklistStyle", "ChecklistTransport", "ChecklistTrustedControls"], path: "Sources/ChecklistApp/Tickets/Groups"),
        .target(name: "ChecklistTicketActions", dependencies: ["ChecklistWatchCore", "ChecklistOwner", "ChecklistStyle", "ChecklistTransport", "ChecklistTrustedControls"], path: "Sources/ChecklistApp/Tickets/Actions"),
        .target(name: "ChecklistListOptions", dependencies: ["ChecklistWatchCore", "ChecklistOwner", "ChecklistStyle", "ChecklistTransport", "ChecklistIntegrations", "ChecklistTrustedControls"], path: "Sources/ChecklistApp/Tickets/ListOptions"),
        .target(name: "ChecklistWorkReview", dependencies: ["ChecklistWatchCore", "ChecklistOwner", "ChecklistStyle", "ChecklistTransport", "ChecklistTrustedControls"], path: "Sources/ChecklistApp/Tickets/WorkReview"),
        .target(name: "ChecklistDetailFeatures", dependencies: ["ChecklistWatchCore", "ChecklistOwner", "ChecklistStyle", "ChecklistTransport", "ChecklistCapture", "ChecklistTrustedControls"], path: "Sources/ChecklistApp/Tickets/DetailFeatures"),
        .target(
            name: "ChecklistOverview",
            dependencies: ["ChecklistTransport", "ChecklistStyle", "ChecklistOwner", "ChecklistWatchCore"],
            path: "Sources/ChecklistApp",
            exclude: ["App", "Connection", "Agents", "Tickets", "NativeHandoff", "Style", "Transport",
                      "NeedsYou", "OwnerActions", "Evidence", "Capture", "Media", "ProjectSettings", "Settings", "Storage"],
            sources: ["Overview"]
        ),
        .target(name: "ChecklistProjectSettings", dependencies: ["ChecklistOwner", "ChecklistStyle", "ChecklistTransport"], path: "Sources/ChecklistApp/ProjectSettings"),
        .target(
            name: "ChecklistPreferences",
            dependencies: ["ChecklistTransport", "ChecklistStyle", "ChecklistOwner", "ChecklistIntegrations"],
            path: "Sources/ChecklistApp",
            exclude: ["Agents", "App", "Capture", "Connection", "Evidence", "Media", "NativeHandoff",
                      "NeedsYou", "Overview", "OwnerActions", "ProjectSettings", "Style", "Tickets", "Transport"],
            sources: ["Settings", "Storage"]
        ),
        .target(name: "ChecklistMedia", dependencies: ["ChecklistOwner", "ChecklistStyle", "ChecklistTransport"], path: "Sources/ChecklistApp/Media"),
        .executableTarget(
            name: "ChecklistApp",
            dependencies: ["ChecklistTransport", "ChecklistStyle", "ChecklistOwner", "ChecklistWatchCore", "ChecklistCapture",
                           "ChecklistOverview", "ChecklistQuickCapture", "ChecklistNativeHandoff", "ChecklistGroups",
                           "ChecklistTicketActions", "ChecklistListOptions", "ChecklistWorkReview", "ChecklistDetailFeatures",
                           "ChecklistProjectSettings", "ChecklistPreferences", "ChecklistMedia", "ChecklistSharedWeb",
                           "ChecklistNeedsYou", "ChecklistNeedsYouPlace", "ChecklistIntegrations", "ChecklistTicketPages",
                           "ChecklistWorkspacePages", "ChecklistWorkspaceSettings", "ChecklistWorkspaceAdminHost",
                           "ChecklistWorkspaceProjectAdmin", "ChecklistWorkspaceStorageAdmin",
                           "ChecklistWorkspaceMediaIntake", "ChecklistWorkspaceMediaLifecycle"],
            path: "Sources/ChecklistApp",
            exclude: ["Transport", "Style", "NeedsYou", "OwnerActions", "Evidence", "Tickets/Model", "Capture", "Overview",
                      "App/QuickCapture", "NativeHandoff", "Tickets/Groups", "Tickets/Actions", "Tickets/ListOptions",
                      "Tickets/WorkReview", "Tickets/DetailFeatures", "ProjectSettings", "Settings", "Storage", "Media",
                      "Agents/T3Ticket.swift", "Agents/T3TicketActions.swift"]
        ),
        // The web view class of all shared pages, with its presses and its keyboard rule. It knows no page.
        .target(name: "ChecklistPageBrowser", dependencies: ["ChecklistTrustedControls"]),
        .target(name: "ChecklistSharedWeb", dependencies: [
            "ChecklistTransport", "ChecklistEvidence", "ChecklistOwner", "ChecklistProjectSettings",
            "ChecklistStyle", "ChecklistWatchCore", "ChecklistMedia", "ChecklistTrustedControls", "ChecklistPageBrowser",
        ]),
        // Values and protocols only; imports zero internal modules.
        .target(name: "ChecklistTicketIntents"),
        // Tickets surface alone; imports Foundation/SwiftUI, ChecklistSharedWeb and ChecklistTicketIntents only.
        .target(name: "ChecklistSharedTickets", dependencies: ["ChecklistSharedWeb", "ChecklistTicketIntents"]),
        // Native panel router, frame and row menu; never imports WebKit or shared web modules.
        .target(name: "ChecklistTicketPanels", dependencies: ["ChecklistTicketIntents", "ChecklistTrustedControls", "ChecklistStyle"]),
        .target(name: "ChecklistNotePanels", dependencies: panelBase + ["ChecklistDetailFeatures"]),
        .target(name: "ChecklistEditPanels", dependencies: panelBase + ["ChecklistTicketActions", "ChecklistGroups", "ChecklistCapture"]),
        .target(name: "ChecklistGroupPanels", dependencies: panelBase + ["ChecklistGroups", "ChecklistListOptions"]),
        .target(name: "ChecklistWorkPanels", dependencies: panelBase + ["ChecklistWorkReview", "ChecklistNativeHandoff"]),
        // Joins the ticket pages, router and providers.
        .target(name: "ChecklistTicketPages", dependencies: [
            "ChecklistTicketIntents", "ChecklistSharedTickets", "ChecklistTicketPanels", "ChecklistNotePanels",
            "ChecklistEditPanels", "ChecklistGroupPanels", "ChecklistWorkPanels", "ChecklistTrustedControls",
            "ChecklistSharedWeb", "ChecklistStyle", "ChecklistTransport", "ChecklistWatchCore", "ChecklistListOptions",
        ]),
        .testTarget(name: "ChecklistSharedWebTests", dependencies: [
            "ChecklistApp", "ChecklistSharedWeb", "ChecklistTrustedControls", "ChecklistNeedsYou",
            "ChecklistNeedsYouPlace", "ChecklistTransferQueue", "ChecklistTransport", "ChecklistTestSurface", "ChecklistTestViews",
        ]),
        .testTarget(name: "ChecklistWatchTests", dependencies: [
            "ChecklistApp", "ChecklistTransport", "ChecklistOwner", "ChecklistWatchCore", "ChecklistCapture", "ChecklistOverview",
            "ChecklistQuickCapture", "ChecklistGroups", "ChecklistTicketActions", "ChecklistListOptions", "ChecklistWorkReview", "ChecklistDetailFeatures",
        ]),
        .target(
            name: "ChecklistTestFixtures",
            dependencies: ["ChecklistTransport", "ChecklistOwner"],
            path: "Tests",
            exclude: ["Shared", "ChecklistAgentsTests", "ChecklistEditPanelsTests", "ChecklistFileReferencesTests",
                      "ChecklistGroupPanelsTests", "ChecklistIntegrationsTests", "ChecklistListOptionsTests",
                      "ChecklistNativeHandoffTests",
                      "ChecklistNeedsYouPlaceTests", "ChecklistNotePanelsTests", "ChecklistProjectSettingsTests",
                      "ChecklistRichTextTests", "ChecklistSharedTicketsTests", "ChecklistSharedWebTests",
                      "ChecklistStorageSettingsTests", "ChecklistTestSurface", "ChecklistTestViews",
                      "ChecklistTicketPanelsTests", "ChecklistWatchTests", "ChecklistWorkPanelsTests",
                      "ChecklistWorkspaceAdminHostTests", "ChecklistWorkspaceAdminTests", "ChecklistWorkspacePagesTests",
                      "ChecklistWorkspaceProjectAdminTests", "ChecklistWorkspaceStorageAdminTests",
                      "ChecklistWorkspaceMediaIntakeTests", "ChecklistWorkspaceMediaLifecycleTests",
                      "ChecklistWorkspacePeopleTests", "ChecklistWorkspaceSettingsTests",
                      "ChecklistWorkspaceSummaryTests",
                      "ChecklistOwnerActionsTests/ApprovalAndNoteTests.swift", "ChecklistOwnerActionsTests/ConnectionUnlockRecoveryTests.swift",
                      "ChecklistOwnerActionsTests/Fixtures", "ChecklistOwnerActionsTests/Fixtures.swift",
                      "ChecklistOwnerActionsTests/MediaActionTests.swift", "ChecklistOwnerActionsTests/MediaContextActionTests.swift",
                      "ChecklistOwnerActionsTests/MediaCountTests.swift", "ChecklistOwnerActionsTests/MediaDecisionStepTests.swift",
                      "ChecklistOwnerActionsTests/MediaFixture.swift", "ChecklistOwnerActionsTests/MediaInterruptionTests.swift",
                      "ChecklistOwnerActionsTests/MediaLiveNetwork.swift", "ChecklistOwnerActionsTests/MediaPendingBarTests.swift",
                      "ChecklistOwnerActionsTests/MediaPublicationTests.swift", "ChecklistOwnerActionsTests/MediaReviewRouteTests.swift",
                      "ChecklistOwnerActionsTests/MediaTakeNetwork.swift",
                      "ChecklistOwnerActionsTests/MediaWorkspaceRenderTests.swift", "ChecklistOwnerActionsTests/MediaWorkspaceTests.swift",
                      "ChecklistOwnerActionsTests/MockHTTPS.swift", "ChecklistOwnerActionsTests/OpenedOriginalTests.swift",
                      "ChecklistOwnerActionsTests/OwnerActionsTests.swift", "ChecklistOwnerActionsTests/OwnerInboxStreamTests.swift",
                      "ChecklistOwnerActionsTests/Requests", "ChecklistOwnerActionsTests/SecondReadTests.swift", "ChecklistTransportTests/AppStartupCommandTests.swift",
                      "ChecklistTransportTests/CutoverBackupTests.swift", "ChecklistTransportTests/JoinOwnerCommandsTests.swift",
                      "ChecklistTransportTests/MachineApprovalTests.swift", "ChecklistTransportTests/MachineApprovalWire.swift",
                      "ChecklistTransportTests/MachineContainerApprovalTests.swift", "ChecklistTransportTests/MediaChangeRuleTests.swift",
                      "ChecklistTransportTests/MediaDecisionRecoveryTransportTests.swift", "ChecklistTransportTests/NativeAssetTests.swift",
                      "ChecklistTransportTests/OwnerCutoverTests.swift", "ChecklistTransportTests/OwnerReconnectTests.swift",
                      "ChecklistTransportTests/OwnerSigningRecoveryTests.swift", "ChecklistTransportTests/PrivateFileStoreTests.swift",
                      "ChecklistTransportTests/ProjectCommandTests.swift", "ChecklistTransportTests/ProjectionInvalidationTests.swift",
                      "ChecklistTransportTests/ProjectionReadTests.swift", "ChecklistTransportTests/QueuedTransferTests.swift",
                      "ChecklistTransportTests/RetainedResumeScopeTests.swift", "ChecklistTransportTests/StreamTests.swift",
                      "ChecklistTransportTests/TransferTests.swift", "ChecklistTransportTests/TransportTests.swift"],
            sources: ["ChecklistTransportTests/Fixtures.swift", "ChecklistTransportTests/MockHTTPS.swift", "ChecklistOwnerActionsTests/OwnerFixture.swift"]
        ),
        .testTarget(
            name: "ChecklistNeedsYouTests",
            dependencies: ["ChecklistApp", "ChecklistNeedsYou", "ChecklistFileReferences", "ChecklistOwner",
                           "ChecklistTransport", "ChecklistTrustedControls", "ChecklistTestFixtures", "ChecklistTestViews"],
            path: "Tests/ChecklistOwnerActionsTests",
            exclude: ["ApprovalAndNoteTests.swift", "ConnectionUnlockRecoveryTests.swift", "Fixtures", "Fixtures.swift",
                      "MediaActionTests.swift", "MediaContextActionTests.swift", "MediaCountTests.swift",
                      "MediaDecisionStepTests.swift", "MediaFixture.swift", "MediaInterruptionTests.swift",
                      "MediaLiveNetwork.swift", "MediaPendingBarTests.swift", "MediaPublicationTests.swift",
                      "MediaReviewRouteTests.swift", "MediaTakeNetwork.swift",
                      "MediaWorkspaceRenderTests.swift", "MediaWorkspaceTests.swift", "MockHTTPS.swift",
                      "OpenedOriginalTests.swift", "OwnerActionsTests.swift", "OwnerFixture.swift", "SecondReadTests.swift"],
            sources: ["Requests", "OwnerInboxStreamTests.swift"]
        ),
        .testTarget(
            name: "ChecklistFileReferencesTests",
            dependencies: ["ChecklistCapture", "ChecklistFileReferences", "ChecklistNeedsYou", "ChecklistNeedsYouPlace",
                           "ChecklistOwner", "ChecklistSharedNeedsYou", "ChecklistSharedWeb",
                           "ChecklistTransport", "ChecklistTestFixtures"]
        ),
        .testTarget(name: "ChecklistNeedsYouPlaceTests", dependencies: [
            "ChecklistApp", "ChecklistNeedsYouPlace", "ChecklistNeedsYou", "ChecklistEvidence", "ChecklistMedia",
            "ChecklistOwner", "ChecklistSharedNeedsYou", "ChecklistSharedWeb", "ChecklistStyle", "ChecklistTransport",
            "ChecklistTestFixtures", "ChecklistTestViews",
        ], exclude: ["Fixtures"]),
        .testTarget(name: "ChecklistTransportTests", dependencies: ["ChecklistTransport", "ChecklistSharedWeb", "ChecklistTestFixtures"], exclude: ["Fixtures.swift", "MockHTTPS.swift"]),
        // A page of another module, with nothing but the shared web module in reach.
        .target(name: "ChecklistTestSurface", dependencies: ["ChecklistSharedWeb"], path: "Tests/ChecklistTestSurface"),
        // One hosted view for the test targets that press and draw real views.
        .target(name: "ChecklistTestViews", path: "Tests/ChecklistTestViews"),
        .testTarget(
            name: "ChecklistOwnerActionsTests",
            dependencies: ["ChecklistApp", "ChecklistTransport", "ChecklistOwner", "ChecklistStyle", "ChecklistMedia",
                           "ChecklistNeedsYou", "ChecklistTestViews", "ChecklistTestFixtures"],
            exclude: ["Fixtures.swift", "MockHTTPS.swift", "OwnerFixture.swift", "Requests", "OwnerInboxStreamTests.swift"],
            resources: [.copy("Fixtures/mixed-draft-publication.json")]
        ),
        .testTarget(name: "ChecklistAgentsTests", dependencies: ["ChecklistApp", "ChecklistNativeHandoff", "ChecklistTransport", "ChecklistOwner"]),
        .testTarget(name: "ChecklistNativeHandoffTests", dependencies: ["ChecklistApp", "ChecklistTransport", "ChecklistOwner", "ChecklistWatchCore", "ChecklistNativeHandoff", "ChecklistNeedsYou"]),
        .testTarget(name: "ChecklistListOptionsTests", dependencies: ["ChecklistListOptions", "ChecklistOwner", "ChecklistTransport"]),
        .testTarget(name: "ChecklistProjectSettingsTests", dependencies: ["ChecklistProjectSettings", "ChecklistOwner", "ChecklistStyle", "ChecklistTransport"]),
        .testTarget(name: "ChecklistStorageSettingsTests", dependencies: [
            "ChecklistPreferences", "ChecklistOwner", "ChecklistTransport", "ChecklistStyle", "ChecklistMedia",
            "ChecklistTestViews", "ChecklistSharedWeb", "ChecklistNeedsYou", "ChecklistTrustedControls",
        ]),
        .testTarget(name: "ChecklistIntegrationsTests", dependencies: ["ChecklistIntegrations", "ChecklistPreferences", "ChecklistTransport", "ChecklistTestFixtures"]),
        .testTarget(name: "ChecklistSharedTicketsTests", dependencies: ["ChecklistSharedTickets", "ChecklistTicketIntents", "ChecklistSharedWeb", "ChecklistTransport"], exclude: ["Fixtures"]),
        .testTarget(name: "ChecklistTicketPanelsTests", dependencies: [
            "ChecklistTicketPanels", "ChecklistTicketPages", "ChecklistTicketIntents", "ChecklistSharedTickets",
            "ChecklistSharedWeb", "ChecklistTrustedControls", "ChecklistTicketActions", "ChecklistListOptions",
            "ChecklistWatchCore", "ChecklistOwner", "ChecklistTransport", "ChecklistTestFixtures", "ChecklistTestViews",
        ]),
        .testTarget(name: "ChecklistRichTextTests", dependencies: ["ChecklistDetailFeatures", "ChecklistStyle", "ChecklistTransport"]),
        .testTarget(name: "ChecklistNotePanelsTests", dependencies: ["ChecklistNotePanels"] + panelTestBase),
        .testTarget(name: "ChecklistEditPanelsTests", dependencies: ["ChecklistEditPanels"] + panelTestBase),
        .testTarget(name: "ChecklistGroupPanelsTests", dependencies: ["ChecklistGroupPanels", "ChecklistGroups", "ChecklistListOptions"] + panelTestBase),
        .testTarget(name: "ChecklistWorkPanelsTests", dependencies: ["ChecklistWorkPanels", "ChecklistWorkReview", "ChecklistNativeHandoff"] + panelTestBase),
        .testTarget(
            name: "ChecklistWorkspacePagesTests",
            dependencies: ["ChecklistWorkspacePages", "ChecklistWorkspacePeople", "ChecklistWorkspaceSummary",
                           "ChecklistWorkspaceSettings", "ChecklistSharedWeb", "ChecklistSharedNeedsYou", "ChecklistSharedTickets", "ChecklistWatchCore", "ChecklistTransport",
                           "ChecklistOverview", "ChecklistTestFixtures", "ChecklistStyle", "ChecklistWorkspaceAdminHost",
                           "ChecklistWorkspaceMediaIntake", "ChecklistWorkspaceMediaLifecycle", "ChecklistTicketIntents", "ChecklistTestViews"]
        ),
        .testTarget(
            name: "ChecklistWorkspacePeopleTests",
            dependencies: ["ChecklistWorkspacePeople", "ChecklistSharedWeb"]
        ),
        .testTarget(
            name: "ChecklistWorkspaceSummaryTests",
            dependencies: ["ChecklistWorkspaceSummary", "ChecklistSharedWeb"]
        ),
        .testTarget(
            name: "ChecklistWorkspaceSettingsTests",
            dependencies: ["ChecklistWorkspaceSettings", "ChecklistWatchCore", "ChecklistTransport",
                           "ChecklistOwner", "ChecklistProjectSettings", "ChecklistTestFixtures"]
        ),
        .testTarget(
            name: "ChecklistWorkspaceAdminHostTests",
            dependencies: ["ChecklistWorkspaceAdminHost", "ChecklistSharedWeb", "ChecklistTransport"]
        ),
        .testTarget(name: "ChecklistWorkspaceProjectAdminTests",
                    dependencies: adminTestBase + ["ChecklistWorkspaceProjectAdmin", "ChecklistProjectSettings"]),
        .testTarget(name: "ChecklistWorkspaceStorageAdminTests",
                    dependencies: adminTestBase + ["ChecklistWorkspaceStorageAdmin", "ChecklistPreferences"]),
        .testTarget(name: "ChecklistWorkspaceMediaIntakeTests",
                    dependencies: adminTestBase + ["ChecklistWorkspaceMediaIntake", "ChecklistMedia"]),
        .testTarget(name: "ChecklistWorkspaceMediaLifecycleTests",
                    dependencies: adminTestBase + ["ChecklistWorkspaceMediaLifecycle", "ChecklistMedia"]),
        .testTarget(
            name: "ChecklistWorkspaceAdminTests",
            dependencies: ["ChecklistWorkspaceSettings", "ChecklistPreferences", "ChecklistTransport",
                           "ChecklistOwner", "ChecklistStyle", "ChecklistMedia", "ChecklistTestFixtures"]
        ),
    ]
)
