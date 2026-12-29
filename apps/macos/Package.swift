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
let watchDeps: [Target.Dependency] = ["ChecklistWatchCore", "ChecklistOwner", "ChecklistStyle", "ChecklistTransport", "ChecklistTrustedControls"]

let package = Package(
    name: "ChecklistRemoteMac",
    platforms: [.macOS(.v14)],
    products: [.executable(name: "ChecklistApp", targets: ["ChecklistApp"])],
    targets: [
        // Core transport, wire models, and style leaves
        .target(name: "ChecklistTransportCore"),
        .target(name: "ChecklistTransport", dependencies: ["ChecklistTransportCore"]),
        .target(name: "ChecklistStyle"),
        .target(name: "ChecklistTrustedControls"),
        .target(name: "ChecklistTicketIntents"),
        .target(name: "ChecklistIntegrationModels"),
        .target(name: "ChecklistIntegrations", dependencies: ["ChecklistIntegrationModels", "ChecklistStyle"]),
        .target(name: "ChecklistPageBrowser", dependencies: ["ChecklistTrustedControls"]),

        // Domain, owner actions, evidence, and feature libraries
        .target(name: "ChecklistEvidence", dependencies: ["ChecklistTransport", "ChecklistStyle"]),
        .target(name: "ChecklistOwner", dependencies: ["ChecklistTransport", "ChecklistStyle", "ChecklistEvidence"]),
        .target(name: "ChecklistFileReferences", dependencies: ["ChecklistTransport", "ChecklistOwner"]),
        .target(name: "ChecklistWatchCore", dependencies: ["ChecklistTransport", "ChecklistOwner", "ChecklistIntegrationModels"]),
        .target(name: "ChecklistNeedsYou", dependencies: watchDeps + ["ChecklistFileReferences", "ChecklistEvidence"]),
        .target(name: "ChecklistCapture", dependencies: ["ChecklistFileReferences", "ChecklistTransport", "ChecklistStyle", "ChecklistOwner", "ChecklistTrustedControls"]),
        .target(name: "ChecklistQuickCapture", dependencies: ["ChecklistCapture", "ChecklistStyle"]),
        .target(name: "ChecklistOverview", dependencies: ["ChecklistTransport", "ChecklistStyle", "ChecklistOwner", "ChecklistWatchCore"]),
        .target(name: "ChecklistNativeHandoff", dependencies: watchDeps + ["ChecklistOverview"]),
        .target(name: "ChecklistGroups", dependencies: watchDeps),
        .target(name: "ChecklistTicketActions", dependencies: watchDeps),
        .target(name: "ChecklistListOptions", dependencies: watchDeps),
        .target(name: "ChecklistWorkReview", dependencies: watchDeps),
        .target(name: "ChecklistDetailFeatures", dependencies: watchDeps + ["ChecklistCapture"]),
        .target(name: "ChecklistProjectSettings", dependencies: ["ChecklistOwner", "ChecklistStyle", "ChecklistTransport"]),
        .target(name: "ChecklistPreferences", dependencies: ["ChecklistTransport", "ChecklistStyle", "ChecklistOwner"]),
        .target(name: "ChecklistIntegrationsSettings", dependencies: ["ChecklistIntegrations", "ChecklistPreferences", "ChecklistOwner", "ChecklistStyle", "ChecklistTransport"]),
        .target(name: "ChecklistMedia", dependencies: ["ChecklistOwner", "ChecklistStyle", "ChecklistTransport"]),

        // Shared web surfaces and workspace pages
        .target(name: "ChecklistSharedWeb", dependencies: ["ChecklistTransport", "ChecklistEvidence", "ChecklistOwner", "ChecklistProjectSettings", "ChecklistStyle", "ChecklistWatchCore", "ChecklistMedia", "ChecklistTrustedControls", "ChecklistPageBrowser"]),
        .target(name: "ChecklistSharedNeedsYou", dependencies: ["ChecklistSharedWeb"]),
        .target(name: "ChecklistNeedsYouPlace", dependencies: ["ChecklistNeedsYou", "ChecklistFileReferences", "ChecklistEvidence", "ChecklistOwner", "ChecklistPreferences", "ChecklistSharedNeedsYou", "ChecklistSharedWeb", "ChecklistStyle", "ChecklistTransport", "ChecklistWatchCore"]),
        .target(name: "ChecklistSharedTickets", dependencies: ["ChecklistSharedWeb", "ChecklistTicketIntents"]),
        .target(name: "ChecklistTicketPanels", dependencies: ["ChecklistTicketIntents", "ChecklistTrustedControls", "ChecklistStyle"]),
        .target(name: "ChecklistNotePanels", dependencies: panelBase + ["ChecklistDetailFeatures"]),
        .target(name: "ChecklistEditPanels", dependencies: panelBase + ["ChecklistTicketActions", "ChecklistGroups", "ChecklistCapture"]),
        .target(name: "ChecklistGroupPanels", dependencies: panelBase + ["ChecklistGroups", "ChecklistListOptions"]),
        .target(name: "ChecklistWorkPanels", dependencies: panelBase + ["ChecklistWorkReview", "ChecklistNativeHandoff"]),
        .target(name: "ChecklistTicketPages", dependencies: ["ChecklistTicketIntents", "ChecklistSharedTickets", "ChecklistTicketPanels", "ChecklistNotePanels", "ChecklistEditPanels", "ChecklistGroupPanels", "ChecklistWorkPanels", "ChecklistTrustedControls", "ChecklistSharedWeb", "ChecklistStyle", "ChecklistTransport", "ChecklistWatchCore", "ChecklistListOptions"]),
        .target(name: "ChecklistWorkspaceAdminHost", dependencies: ["ChecklistSharedWeb", "ChecklistOwner", "ChecklistTransport"]),
        .target(name: "ChecklistWorkspaceProjectAdmin", dependencies: adminBase + ["ChecklistProjectSettings"]),
        .target(name: "ChecklistWorkspaceStorageAdmin", dependencies: adminBase + ["ChecklistPreferences", "ChecklistWatchCore"]),
        .target(name: "ChecklistWorkspaceMediaIntake", dependencies: adminBase + ["ChecklistMedia"]),
        .target(name: "ChecklistWorkspaceMediaLifecycle", dependencies: adminBase + ["ChecklistMedia"]),
        .target(name: "ChecklistWorkspaceSettings", dependencies: ["ChecklistWatchCore", "ChecklistStyle", "ChecklistProjectSettings", "ChecklistOwner", "ChecklistTransport"]),
        .target(name: "ChecklistWorkspacePeople", dependencies: ["ChecklistSharedWeb"]),
        .target(name: "ChecklistWorkspaceSummary", dependencies: ["ChecklistSharedWeb"]),
        .target(name: "ChecklistWorkspacePages", dependencies: ["ChecklistSharedWeb", "ChecklistWorkspacePeople", "ChecklistWorkspaceSummary", "ChecklistWorkspaceSettings", "ChecklistOverview", "ChecklistOwner", "ChecklistStyle", "ChecklistTransport", "ChecklistWatchCore", "ChecklistPreferences", "ChecklistWorkspaceAdminHost", "ChecklistWorkspaceProjectAdmin", "ChecklistWorkspaceStorageAdmin", "ChecklistWorkspaceMediaIntake", "ChecklistWorkspaceMediaLifecycle"]),
        .target(name: "ChecklistConnection", dependencies: ["ChecklistTransport", "ChecklistWatchCore", "ChecklistNeedsYou", "ChecklistOwner", "ChecklistPreferences", "ChecklistSharedWeb", "ChecklistStyle"]),
        .target(name: "ChecklistWorkspaceWindow", dependencies: ["ChecklistMedia", "ChecklistOwner", "ChecklistStyle", "ChecklistTransport", "ChecklistWatchCore", "ChecklistWorkspaceAdminHost", "ChecklistSharedWeb", "ChecklistTicketPages", "ChecklistNeedsYou", "ChecklistNeedsYouPlace", "ChecklistWorkspacePages", "ChecklistPreferences"]),

        // Application executable
        .executableTarget(name: "ChecklistApp", dependencies: [
            "ChecklistTransport", "ChecklistStyle", "ChecklistOwner", "ChecklistWatchCore", "ChecklistCapture",
            "ChecklistOverview", "ChecklistQuickCapture", "ChecklistNativeHandoff", "ChecklistGroups",
            "ChecklistTicketActions", "ChecklistListOptions", "ChecklistWorkReview", "ChecklistDetailFeatures",
            "ChecklistProjectSettings", "ChecklistPreferences", "ChecklistIntegrationsSettings", "ChecklistMedia",
            "ChecklistSharedWeb", "ChecklistNeedsYou", "ChecklistNeedsYouPlace", "ChecklistIntegrations",
            "ChecklistTicketPages", "ChecklistWorkspacePages", "ChecklistWorkspaceSettings",
            "ChecklistWorkspaceAdminHost", "ChecklistWorkspaceProjectAdmin", "ChecklistWorkspaceStorageAdmin",
            "ChecklistWorkspaceMediaIntake", "ChecklistWorkspaceMediaLifecycle", "ChecklistConnection", "ChecklistWorkspaceWindow",
        ]),

        // Shared test support libraries (physical folders under Tests/)
        .target(name: "ChecklistTestFixtures", dependencies: ["ChecklistTransport", "ChecklistOwner"], path: "Tests/ChecklistTestFixtures"),
        .target(name: "ChecklistTestSurface", dependencies: ["ChecklistSharedWeb"], path: "Tests/ChecklistTestSurface"),
        .target(name: "ChecklistTestViews", path: "Tests/ChecklistTestViews"),
        .target(name: "ChecklistMediaTestFixtures", dependencies: ["ChecklistTestFixtures", "ChecklistTestViews", "ChecklistSharedWeb", "ChecklistMedia", "ChecklistOwner", "ChecklistStyle", "ChecklistTransport"], path: "Tests/ChecklistMediaTestFixtures"),

        // Test targets
        .testTarget(name: "ChecklistTransportTests", dependencies: ["ChecklistTransport", "ChecklistSharedWeb", "ChecklistTestFixtures"]),
        .testTarget(name: "ChecklistSharedWebTests", dependencies: ["ChecklistSharedWeb", "ChecklistPageBrowser", "ChecklistTrustedControls", "ChecklistNeedsYou", "ChecklistNeedsYouPlace", "ChecklistTransportCore", "ChecklistTransport", "ChecklistOwner", "ChecklistMedia", "ChecklistStyle", "ChecklistTestFixtures", "ChecklistMediaTestFixtures", "ChecklistTestSurface", "ChecklistTestViews"]),
        .testTarget(name: "ChecklistSharedPageWindowTests", dependencies: ["ChecklistApp", "ChecklistSharedWeb", "ChecklistTrustedControls", "ChecklistNeedsYou", "ChecklistNeedsYouPlace", "ChecklistSharedNeedsYou", "ChecklistTransport", "ChecklistWatchCore", "ChecklistWorkspaceWindow", "ChecklistConnection", "ChecklistTestFixtures", "ChecklistTestViews"]),
        .testTarget(name: "ChecklistWatchTests", dependencies: ["ChecklistTransport", "ChecklistOwner", "ChecklistEvidence", "ChecklistStyle", "ChecklistWatchCore", "ChecklistCapture", "ChecklistOverview", "ChecklistQuickCapture", "ChecklistGroups", "ChecklistTicketActions", "ChecklistListOptions", "ChecklistWorkReview", "ChecklistDetailFeatures", "ChecklistNeedsYou", "ChecklistFileReferences", "ChecklistTrustedControls", "ChecklistProjectSettings", "ChecklistPreferences", "ChecklistMedia", "ChecklistSharedWeb", "ChecklistTicketPages", "ChecklistWorkspaceSettings", "ChecklistConnection", "ChecklistWorkspaceWindow", "ChecklistTestFixtures", "ChecklistTestViews"]),
        .testTarget(name: "ChecklistNeedsYouTests", dependencies: ["ChecklistConnection", "ChecklistNeedsYou", "ChecklistNeedsYouPlace", "ChecklistSharedNeedsYou", "ChecklistFileReferences", "ChecklistOwner", "ChecklistStyle", "ChecklistTransport", "ChecklistWatchCore", "ChecklistTrustedControls", "ChecklistTestFixtures", "ChecklistTestViews"]),
        .testTarget(name: "ChecklistFileReferencesTests", dependencies: ["ChecklistCapture", "ChecklistFileReferences", "ChecklistNeedsYou", "ChecklistNeedsYouPlace", "ChecklistOwner", "ChecklistSharedNeedsYou", "ChecklistSharedWeb", "ChecklistTransport", "ChecklistTestFixtures"]),
        .testTarget(name: "ChecklistNeedsYouPlaceTests", dependencies: ["ChecklistWorkspaceWindow", "ChecklistNeedsYouPlace", "ChecklistNeedsYou", "ChecklistEvidence", "ChecklistMedia", "ChecklistOwner", "ChecklistSharedNeedsYou", "ChecklistSharedWeb", "ChecklistTicketPages", "ChecklistStyle", "ChecklistTransport", "ChecklistWatchCore", "ChecklistPreferences", "ChecklistTestFixtures", "ChecklistTestViews"], resources: [.copy("Fixtures/alert-replies.json")]),
        .testTarget(name: "ChecklistOwnerActionsTests", dependencies: ["ChecklistApp", "ChecklistConnection", "ChecklistWorkspaceWindow", "ChecklistTransport", "ChecklistOwner", "ChecklistStyle", "ChecklistMedia", "ChecklistNeedsYou", "ChecklistTestViews", "ChecklistTestFixtures"], resources: [.copy("Fixtures/mixed-draft-publication.json")]),
        .testTarget(name: "ChecklistAgentsTests", dependencies: ["ChecklistApp", "ChecklistNativeHandoff", "ChecklistMedia", "ChecklistOverview", "ChecklistSharedWeb", "ChecklistStyle", "ChecklistWatchCore", "ChecklistTransport", "ChecklistOwner", "ChecklistTestFixtures"]),
        .testTarget(name: "ChecklistNativeHandoffTests", dependencies: ["ChecklistWorkspaceWindow", "ChecklistTransport", "ChecklistOwner", "ChecklistWatchCore", "ChecklistNativeHandoff", "ChecklistNeedsYou", "ChecklistSharedWeb", "ChecklistWorkReview", "ChecklistTestFixtures"]),
        .testTarget(name: "ChecklistListOptionsTests", dependencies: ["ChecklistListOptions", "ChecklistOwner", "ChecklistTransport", "ChecklistTestFixtures"]),
        .testTarget(name: "ChecklistProjectSettingsTests", dependencies: ["ChecklistProjectSettings", "ChecklistOwner", "ChecklistStyle", "ChecklistTransport", "ChecklistTestFixtures"]),
        .testTarget(name: "ChecklistStorageSettingsTests", dependencies: ["ChecklistPreferences", "ChecklistOwner", "ChecklistTransport", "ChecklistStyle", "ChecklistMedia", "ChecklistTestFixtures", "ChecklistMediaTestFixtures", "ChecklistTestViews", "ChecklistSharedWeb", "ChecklistNeedsYou", "ChecklistTrustedControls"]),
        .testTarget(name: "ChecklistIntegrationsTests", dependencies: ["ChecklistIntegrationModels", "ChecklistIntegrations", "ChecklistIntegrationsSettings", "ChecklistPreferences", "ChecklistTransport", "ChecklistTestFixtures"]),
        .testTarget(name: "ChecklistSharedTicketsTests", dependencies: ["ChecklistSharedTickets", "ChecklistTicketIntents", "ChecklistSharedWeb", "ChecklistTransport"], resources: [.copy("Fixtures/ticket-intents-symbols.txt")]),
        .testTarget(name: "ChecklistTicketPanelsTests", dependencies: ["ChecklistTicketPanels", "ChecklistTicketPages", "ChecklistTicketIntents", "ChecklistSharedTickets", "ChecklistSharedWeb", "ChecklistTrustedControls", "ChecklistTicketActions", "ChecklistListOptions", "ChecklistNotePanels", "ChecklistWatchCore", "ChecklistOwner", "ChecklistTransport", "ChecklistTestFixtures", "ChecklistTestViews"]),
        .testTarget(name: "ChecklistRichTextTests", dependencies: ["ChecklistDetailFeatures", "ChecklistStyle", "ChecklistTransport"]),
        .testTarget(name: "ChecklistNotePanelsTests", dependencies: ["ChecklistNotePanels"] + panelTestBase),
        .testTarget(name: "ChecklistEditPanelsTests", dependencies: ["ChecklistEditPanels"] + panelTestBase),
        .testTarget(name: "ChecklistGroupPanelsTests", dependencies: ["ChecklistGroupPanels", "ChecklistGroups", "ChecklistListOptions"] + panelTestBase),
        .testTarget(name: "ChecklistWorkPanelsTests", dependencies: ["ChecklistWorkPanels", "ChecklistWorkReview", "ChecklistNativeHandoff"] + panelTestBase),
        .testTarget(name: "ChecklistWorkspacePagesTests", dependencies: ["ChecklistWorkspacePages", "ChecklistWorkspacePeople", "ChecklistWorkspaceSummary", "ChecklistWorkspaceSettings", "ChecklistSharedWeb", "ChecklistSharedNeedsYou", "ChecklistSharedTickets", "ChecklistWatchCore", "ChecklistTransport", "ChecklistOverview", "ChecklistTestFixtures", "ChecklistStyle", "ChecklistWorkspaceAdminHost", "ChecklistWorkspaceMediaIntake", "ChecklistWorkspaceMediaLifecycle", "ChecklistTicketIntents", "ChecklistTestViews"]),
        .testTarget(name: "ChecklistWorkspacePeopleTests", dependencies: ["ChecklistWorkspacePeople", "ChecklistSharedWeb"]),
        .testTarget(name: "ChecklistWorkspaceSummaryTests", dependencies: ["ChecklistWorkspaceSummary", "ChecklistSharedWeb"]),
        .testTarget(name: "ChecklistWorkspaceSettingsTests", dependencies: ["ChecklistWorkspaceSettings", "ChecklistWatchCore", "ChecklistTransport", "ChecklistOwner", "ChecklistProjectSettings", "ChecklistTestFixtures"]),
        .testTarget(name: "ChecklistWorkspaceAdminHostTests", dependencies: ["ChecklistWorkspaceAdminHost", "ChecklistSharedWeb", "ChecklistOwner", "ChecklistTransport", "ChecklistTestFixtures"]),
        .testTarget(name: "ChecklistWorkspaceProjectAdminTests", dependencies: adminTestBase + ["ChecklistWorkspaceProjectAdmin", "ChecklistProjectSettings"]),
        .testTarget(name: "ChecklistWorkspaceStorageAdminTests", dependencies: adminTestBase + ["ChecklistWorkspaceStorageAdmin", "ChecklistPreferences"]),
        .testTarget(name: "ChecklistWorkspaceMediaIntakeTests", dependencies: adminTestBase + ["ChecklistWorkspaceMediaIntake", "ChecklistMedia"]),
        .testTarget(name: "ChecklistWorkspaceMediaLifecycleTests", dependencies: adminTestBase + ["ChecklistWorkspaceMediaLifecycle", "ChecklistMedia"]),
        .testTarget(name: "ChecklistWorkspaceAdminTests", dependencies: ["ChecklistWorkspaceSettings", "ChecklistPreferences", "ChecklistTransport", "ChecklistOwner", "ChecklistStyle", "ChecklistMedia", "ChecklistTestFixtures"]),
    ]
)
