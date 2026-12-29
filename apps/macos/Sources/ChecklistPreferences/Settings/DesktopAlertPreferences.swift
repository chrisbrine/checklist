import ChecklistTransport
import Observation
import Foundation

public enum DesktopAlertMode: String, CaseIterable, Sendable {
    case inherit
    case quiet
    case needsYou = "needs_you"
    case all

    var title: String {
        switch self {
        case .inherit: "Use app default"
        case .quiet: "Quiet"
        case .needsYou: "Actionable Needs You"
        case .all: "Needs You and delivery issues"
        }
    }
}

@MainActor @Observable
public final class DesktopAlertPreferences {
    @ObservationIgnored private let defaults: UserDefaults
    private var projects: [String: String]
    private var projectDefaults: [OpaqueID: DesktopAlertMode] = [:]

    var enabled: Bool { didSet { defaults.set(enabled, forKey: "desktopAlertsEnabled") } }
    var mode: DesktopAlertMode { didSet { defaults.set(mode.rawValue, forKey: "desktopAlertDefaultMode") } }

    public init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        enabled = defaults.bool(forKey: "desktopAlertsEnabled")
        mode = DesktopAlertMode(rawValue: defaults.string(forKey: "desktopAlertDefaultMode") ?? "") ?? .needsYou
        projects = defaults.dictionary(forKey: "desktopAlertProjectModes") as? [String: String] ?? [:]
    }

    func projectMode(_ project: String, installation: String) -> DesktopAlertMode {
        projects[key(project, installation: installation)].flatMap(DesktopAlertMode.init) ?? .inherit
    }

    func setProject(_ project: String, installation: String, mode: DesktopAlertMode) {
        projects[key(project, installation: installation)] = mode == .inherit ? nil : mode.rawValue
        defaults.set(projects, forKey: "desktopAlertProjectModes")
    }

    package func updateProjectDefaults(_ values: [OpaqueID: String]) {
        projectDefaults = values.compactMapValues(DesktopAlertMode.init(rawValue:))
    }

    func allows(_ signal: DesktopAlertSignal, installation: String) -> Bool {
        guard enabled else { return false }
        let override = projectMode(signal.project, installation: installation)
        let projectDefault = projectDefaults[signal.project.opaqueID] ?? .inherit
        let effective = override == .inherit ? (projectDefault == .inherit ? mode : projectDefault) : override
        return effective == .all || (effective == .needsYou && signal.kind == .needsYou)
    }

    private func key(_ project: String, installation: String) -> String {
        "\(installation.utf8.count):\(installation)\(project)"
    }
}

public struct DesktopAlertSignal: Hashable, Sendable {
    public enum Kind: String, Codable, Sendable { case needsYou, deliveryIssue }
    public let id: String
    public let project: String
    public let revision: String
    public let kind: Kind
    public let target: StorageLink

    public init(id: String, project: String, revision: String, kind: Kind, target: StorageLink) {
        self.id = id
        self.project = project
        self.revision = revision
        self.kind = kind
        self.target = target
    }
}

struct DesktopAlertPlanner {
    struct Key: Hashable {
        let project: String
        let id: String
        let kind: DesktopAlertSignal.Kind

        init(_ signal: DesktopAlertSignal) {
            project = signal.project
            id = signal.id
            kind = signal.kind
        }
    }

    struct Plan {
        var send: [DesktopAlertSignal]
        var remove: Set<Key>
    }

    private var previous: [Key: DesktopAlertSignal]?
    private var delivered: Set<Key> = []

    @MainActor
    mutating func update(_ signals: [DesktopAlertSignal], preferences: DesktopAlertPreferences,
                         installation: String, authorized: Bool) -> Plan {
        let current = Dictionary(signals.map { (Key($0), $0) }, uniquingKeysWith: { _, latest in latest })
        let eligible = current.filter { authorized && preferences.allows($0.value, installation: installation) }
        let remove = delivered.subtracting(eligible.keys)
        let fresh = eligible.values.filter { signal in
            previous.map { $0[Key(signal)]?.revision != signal.revision || $0[Key(signal)]?.target != signal.target } ?? false
        }
        delivered.subtract(remove)
        previous = current
        return Plan(send: fresh.sorted { $0.id < $1.id }, remove: remove)
    }

    mutating func didSend(_ signal: DesktopAlertSignal) {
        delivered.insert(Key(signal))
    }
}
