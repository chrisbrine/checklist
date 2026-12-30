use super::*;
use checklist_desktop_core::{BridgeOperation, BridgeRequest, PageProject, SurfaceKind};

fn scope() -> DesktopScope {
    DesktopScope::new(
        SurfaceKind::Workspace {
            surface: "workspace".into(),
        },
        vec![PageProject::new("p", "Project", false).unwrap()],
    )
    .unwrap()
}

#[test]
fn clipboard_import_is_a_single_window_snapshot() {
    let import = Clipboard::new("Title\nDescription".into()).unwrap();
    let id = import.id();
    let mut slot = Some(import);
    for input in [
        r#"{"id":"wrong"}"#,
        r#"{"id":"x","id":"y"}"#,
        r#"{"id":"x","path":"/file"}"#,
    ] {
        assert!(Clipboard::take(&mut slot, input).is_err());
    }
    let place = format!("capture_clipboard:{}", json!({"id":id}));
    let Some(Request::Response(reply)) = prepare(&place, &scope(), &mut slot, false).unwrap()
    else {
        panic!()
    };
    assert_eq!(reply, json!({"id":id,"text":"Title\nDescription"}));
    assert!(prepare(&place, &scope(), &mut slot, false).is_err());
    for text in [
        "",
        "/private/path",
        "Attached document: /private/path",
        "Open \"C:\\local\\path\"",
        "FILE:///private/path",
        "file:///secret",
        "C:\\file",
        "owner.access.example",
    ] {
        assert!(Clipboard::new(text.into()).is_err());
    }
}

#[test]
fn advertising_is_bound_to_available_handlers() {
    let mut caps = crate::ipc::capabilities();
    caps.capabilities.clear();
    caps.requests.clear();
    advertise(&mut caps, false, false, false);
    assert!(caps.requests.is_empty());
    assert_eq!(caps.capabilities, ["capture_clipboard"]);
    caps.capabilities.clear();
    advertise(&mut caps, false, false, true);
    assert_eq!(caps.requests, ["open_provider"]);
    assert_eq!(caps.capabilities, ["capture_clipboard", "open_provider"]);
    caps.capabilities.clear();
    caps.requests.clear();
    advertise(&mut caps, true, true, true);
    assert_eq!(
        caps.requests,
        [
            "open_provider",
            "machine_pairing",
            "attachment_reference_save"
        ]
    );
    assert_eq!(caps.capabilities.len(), 5);
    assert!(caps.capabilities.contains(&"capture_reference".to_owned()));
}

#[test]
fn direct_envelopes_keep_view_and_monotonic_sequence() {
    let view = Uuid::new_v4();
    for kind in [
        "machine_pairing",
        "open_provider",
        "attachment_reference_save",
    ] {
        let raw=json!({"operation":kind,"view":view,"version":"1","number":"24","request":{"expected_revision":4}}).to_string();
        let encoded = envelope(&raw).unwrap();
        assert!(BridgeRequest::parse(&encoded, view, 24).is_err());
        assert!(BridgeRequest::parse(&encoded, Uuid::new_v4(), 0).is_err());
        let req = BridgeRequest::parse(&encoded, view, 23).unwrap();
        assert_eq!(req.operation, BridgeOperation::Place);
        assert_eq!(
            req.field("place"),
            format!(
                "native:{kind}:{}",
                json!({"request":{"expected_revision":4}})
            )
        );
        assert!(prepare(req.field("place"), &scope(), &mut None, false).is_err());
        assert!(prepare(req.field("place"), &scope(), &mut None, true).is_err());
    }
    assert!(
        envelope(r#"{"operation":"open_provider","provider":"codex","provider":"t3"}"#).is_err()
    );
    let attack = r#"capture_reference:{"action":"pick","project_id":"foreign"}"#;
    assert!(prepare(attack, &scope(), &mut None, false).is_err());
}

#[test]
fn provider_has_no_prompt_arguments_urls_or_t3() {
    for (provider, name) in [
        ("codex", "Codex"),
        ("claude", "Claude"),
        ("gemini", "Antigravity"),
    ] {
        let app: Provider = serde_json::from_value(json!({"provider":provider})).unwrap();
        assert_eq!(app.provider.name(), name);
    }
    for bad in [
        json!({"provider":"t3"}),
        json!({"provider":"codex","prompt":"hi"}),
        json!({"provider":"claude","args":[]}),
        json!({"provider":"gemini://thread"}),
    ] {
        assert!(serde_json::from_value::<Provider>(bad).is_err());
    }
}
