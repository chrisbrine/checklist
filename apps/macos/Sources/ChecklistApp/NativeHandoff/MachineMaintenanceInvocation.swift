import ChecklistTransport
import Foundation

extension MachineApprovalCommand {
    enum Destination {
        case approval(MachineApprovalIntent.Policy), revocation(MachineRevocation), administration(MachineAdministration)

        var permitUse: MachineApprovalPermit.Use {
            switch self {
            case .approval: .approval
            case .revocation: .revocation
            case .administration(let action):
                switch action.kind { case .associate: .associate; case .rename: .rename; case .grants: .grants }
            }
        }
    }

    struct Invocation {
        static let commands: Set<String> = ["--approve-machine", "--approve-mac-machine", "--approve-container-machine",
                                            "--revoke-computer", "--associate-host", "--rename-computer", "--replace-grants"]
        let digest: String
        let owner: String
        let epoch: String
        let destination: Destination

        init(_ arguments: [String]) throws {
            guard arguments.count >= 4, let command = arguments.first else { throw ClientError.invalidRequest }
            let proof = Array(arguments.suffix(3))
            digest = proof[0]
            owner = proof[1]
            epoch = proof[2]
            let action = Array(arguments.dropFirst().dropLast(3))
            destination = try Self.parse(command, action)
        }

        var use: MachineApprovalPermit.Use { destination.permitUse }
        var pairsMac: Bool { if case .approval(.mac) = destination { true } else { false } }

        private static func parse(_ command: String, _ args: [String]) throws -> Destination {
            switch (command, args.count) {
            case ("--approve-machine", 0): return .approval(.cli)
            case ("--approve-mac-machine", 0): return .approval(.mac)
            case ("--approve-container-machine", 0): return .approval(.container)
            case ("--revoke-computer", 1): return try .revocation(.init(issuer: args[0]))
            case ("--associate-host", 4):
                let host = try MachineHost(computer: args[1], name: args[2], platform: args[3])
                return try .administration(.associate(issuer: args[0], host: host))
            case ("--rename-computer", 2):
                return try .administration(.rename(computer: args[0], name: args[1]))
            case ("--replace-grants", 1...):
                return try .administration(Self.grantTarget(args))
            default: throw ClientError.invalidRequest
            }
        }

        private static func grantTarget(_ args: [String]) throws -> MachineAdministration {
            var capabilities = args.dropFirst()
            let scope: Bool?
            switch capabilities.first {
            case "--all-projects": scope = true
            case "--bound-projects": scope = false
            default: scope = nil
            }
            if scope != nil { capabilities = capabilities.dropFirst() }
            if scope == true, capabilities.isEmpty { throw ClientError.invalidRequest }
            return try .grants(issuer: args[0], capabilities: Array(capabilities), allProjects: scope)
        }

        func intent(_ bytes: Data, permit: MachineApprovalPermit) throws -> Intent {
            switch destination {
            case .approval(let policy): return try .approval(.init(bytes, digest: permit.digest, epoch: permit.epoch, policy: policy))
            case .revocation(let target): return try .revocation(.init(bytes, permit: permit, target: target.issuer))
            case .administration(let target): return try .administration(.init(bytes, permit: permit, target: target))
            }
        }
    }

    enum Intent {
        case approval(MachineApprovalIntent), revocation(MachineRevocationIntent), administration(PinnedMachineAdministration)

        var installation: OwnerInstallation {
            switch self {
            case .approval(let intent): intent.installation
            case .revocation(let intent): intent.installation
            case .administration(let intent): intent.installation
            }
        }
        var isEnrollment: Bool { if case .approval = self { true } else { false } }
    }
}

struct PinnedMachineAdministration: Sendable {
    let installation: OwnerInstallation
    let target: MachineAdministration

    init(_ bytes: Data, permit: MachineApprovalPermit, target: MachineAdministration) throws {
        let original = try MachineApprovalIntent.envelope(bytes, digest: permit.digest, epoch: permit.epoch)
        let encoded = try JSONSerialization.data(withJSONObject: original.body)
        let arguments = try JSONDecoder().decode(WatchValue.self, from: encoded)
        guard arguments == .object(target.arguments), target.kind == .rename || target.identity.opaqueID != permit.issuer.opaqueID
        else { throw ClientError.invalidProof }
        installation = original.installation
        self.target = target
    }
}
