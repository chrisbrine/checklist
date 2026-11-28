import Foundation
import GRDB

/// One store-wide designation, separate from project enrollment and policy.
private struct OrchestratorDesignation: Codable {
    struct Registration: Codable {
        let sessionID: String
        let projectID: String
        let installation: String
        let generation: String
    }

    let revision: Int
    let grantID: String
    let incarnation: String
    let registration: Registration?

    static let key = "checklist-orchestrator-designation"
}

extension CommandRouter {
    private func orchestratorDesignation(_ db: Database) throws -> OrchestratorDesignation? {
        guard let value = try storeString(db,sql:"SELECT value FROM metadata WHERE key=?",arguments:[OrchestratorDesignation.key]) else {return nil}
        let designation = try JSONDecoder().decode(OrchestratorDesignation.self,from:Data(value.utf8))
        return designation.incarnation == incarnation ? designation : nil
    }

    private func currentOrchestratorSession(_ db: Database, designation: OrchestratorDesignation) throws -> JSON? {
        guard let registration = designation.registration else {return nil}
        let session: JSON
        do {session = try record(db,registration.sessionID,type:"session")}
        catch let error as CoreError where error.code == "NOT_FOUND" {return nil}
        guard isDesignatableSession(session),
              EnvelopeStorageIdentity.equal(session["project_id"] as? String,registration.projectID),
              EnvelopeStorageIdentity.equal(session["installation"] as? String,registration.installation),
              EnvelopeStorageIdentity.equal(session["authorization_generation"] as? String,registration.generation),
              try orchestratorBindingRoot(db,session) != nil else {return nil}
        return session
    }

    private func orchestratorBindingRoot(_ db: Database, _ session: JSON) throws -> String? {
        guard let projectID = session["project_id"] as? String,
              let workspace = session["workspace"] as? String,!workspace.isEmpty else {return nil}
        let project: JSON
        do {project = try record(db,projectID,type:"project")}
        catch let error as CoreError where error.code == "NOT_FOUND" {return nil}
        guard let root = project["root_path"] as? String,!root.isEmpty,
              containsPath(root,workspace) else {return nil}
        return root
    }

    private func isDesignatableSession(_ session: JSON) -> Bool {
        session["role"] as? String == "worker" && session["state"] as? String == "connected" &&
            !bool(session,"restore_quarantined") && !bool(session,"owner_revoked") &&
            (session["execution_domain"] as? String)?.isEmpty == false &&
            providerPlugins.plugin(session["provider"] as? String ?? "",requiring:.workSession) != nil
    }

    func orchestratorSettings(_ db: Database, _ caller: Caller) throws -> JSON {
        try owner(caller)
        guard let designation = try orchestratorDesignation(db) else {
            return ["revision":0,"designation":NSNull()]
        }
        guard let registration = designation.registration else {
            return ["revision":designation.revision,"designation":NSNull()]
        }
        let current = try currentOrchestratorSession(db,designation:designation)
        return ["revision":designation.revision,"designation":[
            "session_id":registration.sessionID,"project_id":registration.projectID,
            "label":current?["label"] ?? registration.sessionID,"active":current != nil
        ] as JSON]
    }

    func setOrchestrator(_ db: Database, _ params: JSON, _ caller: Caller) throws -> JSON {
        try owner(caller)
        let prior = try orchestratorDesignation(db)
        if let expected = params["expected_revision"] {
            _ = try ArchiveCleanupJob.integer(expected)
        }
        try revision(params,["revision":prior?.revision ?? 0])
        let registration: OrchestratorDesignation.Registration?
        switch try text(params,"action",max:20) {
        case "designate":
            guard Set(params.keys).isSubset(of:["command_id","expected_revision","action","session_id"]) else {
                throw CoreError("INVALID_INPUT","Choose the exact session to designate.")
            }
            let id = try text(params,"session_id",max:100)
            let session = try record(db,id,type:"session")
            guard isDesignatableSession(session),
                  let project = session["project_id"] as? String,
                  let installation = session["installation"] as? String,
                  let generation = session["authorization_generation"] as? String,
                  try orchestratorBindingRoot(db,session) != nil else {
                throw CoreError("UNVERIFIED_SESSION","Choose a connected native worker with a registered workspace.")
            }
            if prior?.registration?.sessionID == id,
               prior?.registration?.installation == installation,
               prior?.registration?.generation == generation {return try orchestratorSettings(db,caller)}
            registration = .init(sessionID:id,projectID:project,installation:installation,generation:generation)
        case "revoke":
            guard Set(params.keys).isSubset(of:["command_id","expected_revision","action"]) else {
                throw CoreError("INVALID_INPUT","Revoke the current designation.")
            }
            guard prior?.registration != nil else {return try orchestratorSettings(db,caller)}
            registration = nil
        default: throw CoreError("INVALID_INPUT","Choose designate or revoke.")
        }
        let next = OrchestratorDesignation(revision:(prior?.revision ?? 0) + 1,grantID:uuid(),
                                           incarnation:incarnation,registration:registration)
        let value = String(decoding:try JSONEncoder().encode(next),as:UTF8.self)
        try db.execute(sql:"INSERT INTO metadata(key,value) VALUES (?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                       arguments:[OrchestratorDesignation.key,value])
        let subject = registration ?? prior?.registration
        try event(db,caller:caller,project:subject?.projectID,entity:subject?.sessionID,
                  kind:registration == nil ? "checklist_orchestrator_revoked" : "checklist_orchestrator_designated",
                  data:["origin":"human_ui","prior_session_id":prior?.registration?.sessionID as Any? ?? NSNull(),
                        "session_id":subject?.sessionID as Any? ?? NSNull(),"designation_revision":next.revision])
        return try orchestratorSettings(db,caller)
    }

    /// Resolve against the transaction doing the read or write. Transport
    /// authentication and the original workspace grant are still required.
    func orchestratorGrant(_ db: Database, _ caller: Caller) throws -> String? {
        guard caller.role == "worker",let sid = caller.sessionID,
              let domain = caller.executionDomain,!domain.isEmpty,
              let workspace = caller.workspace,
              let designation = try orchestratorDesignation(db),
              let registration = designation.registration,
              EnvelopeStorageIdentity.equal(sid,registration.sessionID),
              EnvelopeStorageIdentity.equal(caller.installation,registration.installation),
              caller.projectIDs.contains(where:{EnvelopeStorageIdentity.equal($0,registration.projectID)}),
              let session = try currentOrchestratorSession(db,designation:designation),
              EnvelopeStorageIdentity.equal(session["execution_domain"] as? String,domain),
              let root = try record(db,registration.projectID,type:"project")["root_path"] as? String,
              !root.isEmpty,containsPath(canonical(root),canonical(workspace)) else {return nil}
        return designation.grantID
    }

    /// The project view uses a distinct generation so revocation followed by
    /// designation never reactivates cross-project claims or deliveries.
    func orchestratorSession(_ db: Database, _ project: String, id: String? = nil) throws -> JSON? {
        guard let designation = try orchestratorDesignation(db),let registration = designation.registration,
              id == nil || EnvelopeStorageIdentity.equal(id,registration.sessionID),
              let session = try currentOrchestratorSession(db,designation:designation),
              !EnvelopeStorageIdentity.equal(session["project_id"] as? String,project),
              !strings(session,"project_ids").contains(where:{EnvelopeStorageIdentity.equal($0,project)}) else {return nil}
        var scoped = session
        scoped["_orchestrator_project_view"] = true
        scoped["project_ids"] = [project]
        scoped["authorization_generation"] = designation.grantID
        return scoped
    }

    func effectiveProjectIDs(_ db: Database, _ caller: Caller) throws -> [String] {
        guard try orchestratorGrant(db,caller) != nil else {return caller.projectIDs}
        return try records(db,type:"project").compactMap {$0["id"] as? String}.sorted()
    }
}
