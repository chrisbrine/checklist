use super::*;

fn launch() -> Launch {
    Launch {
        bundle: "/signed/WebApp".into(),
        digest: "a".repeat(64),
        origin: "https://owner.example".into(),
    }
}

#[test]
fn normal_launch_uses_installed_origin_and_signed_bundle() {
    let expected = launch();
    let args = parse(&expected, &[]).unwrap();
    assert_eq!(args.server.as_ref(), Some(&expected.origin));
    assert_eq!(args.bundle, std::path::Path::new(&expected.bundle));
    assert_eq!(args.bundle_sha256, expected.digest);
    assert!(!args.smoke_test);
}

#[test]
fn fixture_only_receives_a_ca_during_smoke() {
    let ca = "/fixture/ca.pem";
    let args = parse(
        &launch(),
        &["--smoke-test".into(), "--fixture-ca".into(), ca.into()],
    )
    .unwrap();
    assert!(args.smoke_test && args.server.is_none());
    assert_eq!(args.fixture_ca.as_deref(), Some(std::path::Path::new(ca)));
    for flag in ["--server", "--bundle", "--bundle-sha256", "--fixture-ca"] {
        assert!(parse(&launch(), &[flag.into(), ca.into()]).is_err());
    }
}
