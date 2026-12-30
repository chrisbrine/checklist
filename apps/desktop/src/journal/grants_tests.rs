use super::*;

const CID: &str = "22222222-2222-4222-8222-222222222222";
const PID: &str = "33333333-3333-4333-8333-333333333333";
const OTHER_PID: &str = "44444444-4444-4444-8444-444444444444";
const NIL_UUID: &str = "00000000-0000-0000-0000-000000000000";

fn fp() -> String {
    "a".repeat(64)
}

fn intent(route: &str, project: Option<&str>, args: Value) -> Intent {
    Intent {
        route: route.into(),
        project: project.map(str::to_owned),
        args,
    }
}

#[test]
fn grant_body_is_strict_and_only_signature_sorts_capabilities() {
    let input = intent(
        "/v1/auth/issuers/box/grants",
        None,
        json!({"capabilities":["write","read"]}),
    );
    let (_, project, mapped) = canonical(&input).unwrap();
    assert_eq!(project, None);
    assert_eq!(
        mapped,
        json!({"issuer_id":"box","capabilities":["read","write"]})
    );
    assert_eq!(input.args, json!({"capabilities":["write","read"]}));
    let full = intent(
        "/v1/auth/issuers/box/grants",
        None,
        json!({"capabilities":["full"],"all_projects":true}),
    );
    assert_eq!(
        canonical(&full).unwrap().2,
        json!({"issuer_id":"box","capabilities":["full"],"all_projects":true})
    );
    for args in [
        json!({"capabilities":["full","read"]}),
        json!({"capabilities":["read","read"]}),
        json!({"capabilities":["full"],"issuer_id":"other"}),
        json!({"capabilities":["full"],"project_id":"other"}),
    ] {
        assert!(canonical(&intent("/v1/auth/issuers/box/grants", None, args)).is_err());
    }
    let foreign = intent(
        "/v1/auth/project-grants/p1_70/box/revoke",
        Some("q"),
        json!({}),
    );
    assert!(canonical(&foreign).is_err());
}

#[test]
fn canonicalizes_host_rename_and_workspace_revoke_routes() {
    let root = format!("container-folder:{}", "b".repeat(64));
    let (_, p, args) = canonical(&intent(
        &format!("/v1/auth/computers/{CID}/rename"),
        None,
        json!({"name":"Mac Studio"}),
    ))
    .unwrap();
    assert_eq!(
        (p, args),
        (None, json!({"computer_id":CID,"name":"Mac Studio"}))
    );
    let host = json!({"computer_id":CID,"name":"Mac Studio","platform":"macos"});
    let (_, p, args) = canonical(&intent(
        "/v1/auth/issuers/box/host",
        None,
        json!({"host":host}),
    ))
    .unwrap();
    assert_eq!((p, args), (None, json!({"issuer_id":"box","host":host})));
    for scope in [None, Some(PID)] {
        let (_, p, args) = canonical(&intent(
            &format!("/v1/auth/container-workspaces/{root}/revoke"),
            scope,
            json!({"project_id":PID}),
        ))
        .unwrap();
        assert_eq!(
            (p.as_deref(), args),
            (Some(PID), json!({"project_id":PID,"root_ref":root}))
        );
    }
}

#[test]
fn canonicalizes_owner_and_key_approval_enrollments() {
    let owner = json!({"purpose":"additional_owner","target":{"issuer_id":"owner-2","fingerprint":fp(),"purpose":"owner_signing"}});
    let (_, p, args) = canonical(&intent("/v1/auth/owner/enrollments", None, owner)).unwrap();
    assert_eq!(p, None);
    assert!(args["machine"].is_null());

    for (purpose, key_purpose) in [
        ("owner_key_rotation", "owner_signing"),
        ("machine_key_rotation", "machine_attestation"),
    ] {
        let body = json!({
            "purpose": purpose,
            "target": {"issuer_id":"dev-2","fingerprint":fp(),"purpose":key_purpose,"generation":"2"}
        });
        let (_, p, args) =
            canonical(&intent("/v1/auth/issuers/dev-2/key-approvals", None, body)).unwrap();
        assert_eq!(p, None);
        assert!(args["machine"].is_null());
    }
}

#[test]
fn canonicalizes_machine_enrollments_and_omits_default_fields() {
    let machine = json!({
        "purpose":"machine_enroll",
        "target":{"issuer_id":"mach-1","fingerprint":fp(),"purpose":"machine_attestation"},
        "machine":{
            "providers":["gemini","codex"],
            "workspaces":[{
                "id":"ws-1","project_id":PID,"root_ref":"repo","root_fingerprint":fp(),
                "binding_scope":"codex_cli","permission":"write","capabilities":["task_edit","task_create"]
            }],
            "host":null,
            "all_projects":false
        }
    });
    let (_, p, args) = canonical(&intent("/v1/auth/machines/enrollments", None, machine)).unwrap();
    assert_eq!(p, None);
    assert_eq!(args["machine"]["providers"], json!(["codex", "gemini"]));
    assert_eq!(
        args["machine"]["workspaces"][0]["capabilities"],
        json!(["task_create", "task_edit"])
    );
    assert!(args["machine"].get("host").is_none());
    assert!(args["machine"].get("all_projects").is_none());

    let full = json!({
        "purpose":"machine_enroll",
        "target":{"issuer_id":"mach-2","fingerprint":fp(),"purpose":"machine_attestation"},
        "machine":{
            "providers":["claude"],
            "workspaces":[{
                "id":"ws-2","project_id":PID,"root_ref":"repo","root_fingerprint":fp(),
                "binding_scope":"claude_cli","permission":"write","capabilities":["full"]
            }],
            "host":{"computer_id":CID,"name":"Nalgrove","platform":"linux"},
            "all_projects":true
        }
    });
    let (_, _, signed) = canonical(&intent("/v1/auth/machines/enrollments", None, full)).unwrap();
    assert_eq!(signed["machine"]["all_projects"], json!(true));
    assert_eq!(signed["machine"]["host"]["platform"], json!("linux"));
    assert_eq!(
        signed["machine"]["workspaces"][0]["capabilities"],
        json!(["full"])
    );
}

#[test]
fn rejects_malformed_host_and_rename_targets() {
    let host = |id: &str| json!({"host":{"computer_id":id,"name":"Mac","platform":"macos"}});
    let cases = [
        intent(
            "/v1/auth/computers/not-a-uuid/rename",
            None,
            json!({"name":"Mac"}),
        ),
        intent(
            &format!("/v1/auth/computers/{NIL_UUID}/rename"),
            None,
            json!({"name":"Mac"}),
        ),
        intent(
            &format!("/v1/auth/computers/{CID}/rename"),
            None,
            json!({"name":"   "}),
        ),
        intent(
            &format!("/v1/auth/computers/{CID}/rename"),
            None,
            json!({"name":"Mac","computer_id":CID}),
        ),
        intent("/v1/auth/issuers/bad%20id/host", None, host(CID)),
        intent("/v1/auth/issuers/box/host", None, host(NIL_UUID)),
    ];
    for bad in cases {
        assert!(
            canonical(&bad).is_err(),
            "expected refusal for {}",
            bad.route
        );
    }
}

#[test]
fn rejects_malformed_workspace_revoke_targets() {
    let cases = [
        intent(
            "/v1/auth/container-workspaces/container-folder:bad/revoke",
            None,
            json!({"project_id":PID}),
        ),
        intent(
            "/v1/auth/container-workspaces/root-1/revoke",
            Some(OTHER_PID),
            json!({"project_id":PID}),
        ),
        intent(
            "/v1/auth/container-workspaces/root-1/revoke",
            None,
            json!({"project_id":"not-a-uuid"}),
        ),
        intent(
            "/v1/auth/container-workspaces/root-1/revoke",
            None,
            json!({"project_id":PID,"root_ref":"root-1"}),
        ),
    ];
    for bad in cases {
        assert!(
            canonical(&bad).is_err(),
            "expected refusal for {}",
            bad.route
        );
    }
}

#[test]
fn rejects_malformed_enrollment_and_key_approval_targets() {
    let target =
        |id: &str, purpose: &str| json!({"issuer_id":id,"fingerprint":fp(),"purpose":purpose});
    let cases = [
        intent(
            "/v1/auth/issuers/other/key-approvals",
            None,
            json!({"purpose":"owner_key_rotation","target":{"issuer_id":"owner-2","fingerprint":fp(),"purpose":"owner_signing","generation":"2"}}),
        ),
        intent(
            "/v1/auth/issuers/owner-2/key-approvals",
            None,
            json!({"purpose":"owner_key_rotation","target":target("owner-2", "owner_signing")}),
        ),
        intent(
            "/v1/auth/owner/enrollments",
            None,
            json!({"purpose":"machine_enroll","target":target("owner-2", "owner_signing")}),
        ),
        intent(
            "/v1/auth/owner/enrollments",
            None,
            json!({"purpose":"additional_owner","target":target("owner-2", "owner_signing"),"machine":{"providers":["codex"],"workspaces":[]}}),
        ),
        intent(
            "/v1/auth/machines/enrollments",
            None,
            json!({"purpose":"machine_enroll","target":target("mach-1", "machine_attestation")}),
        ),
        intent(
            "/v1/auth/machines/enrollments",
            None,
            json!({"purpose":"machine_enroll","target":target("unknown", "machine_attestation"),"machine":{"providers":["codex"],"workspaces":[]}}),
        ),
        intent(
            "/v1/auth/machines/enrollments",
            None,
            json!({"purpose":"machine_enroll","target":target("mach-1", "machine_attestation"),"machine":{"providers":["codex"],"workspaces":[{"id":"ws","project_id":PID,"root_ref":"r","root_fingerprint":fp(),"binding_scope":"codex_cli","permission":"write","capabilities":["full","read"]}]}}),
        ),
    ];
    for bad in cases {
        assert!(
            canonical(&bad).is_err(),
            "expected refusal for {}",
            bad.route
        );
    }
}
