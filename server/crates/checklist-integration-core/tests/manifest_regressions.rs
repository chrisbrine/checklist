//! Manifest, host/URL allowlist, settings-page and semver regression tests (`f-host-allowlist`, `a-manifest-validation`).

mod support;

use checklist_integration_core::{HostMode, ProviderCategory, RegistryValidationError};

#[test]
fn host_allowlist_rejects_ips_localhost_numeric_tlds_and_bad_ports() {
    let base = support::sample_manifest("alpha", "alpha.example.test", ProviderCategory::CodeHost);
    for bad_host in [
        "127.0.0.1",
        "169.254.169.254",
        "10.0.0.1",
        "localhost",
        "sub.localhost",
        "intranet",
        "foo.123",
    ] {
        let mut m = base.clone();
        m.host.default_host = Some(bad_host.to_owned());
        m.host_allowlist_templates = vec![bad_host.to_owned()];
        assert!(m.validate().is_err(), "expected host {bad_host} to fail");
    }
    for bad_tpl in ["*.localhost", "*.foo.localhost", "*.169.254", "*.com"] {
        let mut m = base.clone();
        m.host_allowlist_templates.push(bad_tpl.to_owned());
        assert!(m.validate().is_err(), "expected template {bad_tpl} to fail");
    }

    let cfg = support::sample_manifest_with_mode(
        "selfhost",
        "git.example.test",
        ProviderCategory::CodeHost,
        HostMode::Configurable,
    );
    cfg.validate().expect("configurable manifest valid");
    for forbidden in [
        "127.0.0.1",
        "169.254.169.254",
        "10.0.0.1",
        "localhost",
        "sub.localhost",
        "intranet",
    ] {
        assert!(!cfg.host_allowed(forbidden, Some(forbidden)));
        let url = format!("https://{forbidden}/admin");
        assert!(!cfg.url_allowed(&url, Some(forbidden)));
    }
    assert!(!cfg.url_allowed("https://[::1]/admin", Some("[::1]")));

    assert!(base.url_allowed("https://alpha.example.test:443/api", None));
    assert!(base.url_allowed("https://alpha.example.test:8443/api", None));
    assert!(base.url_allowed("https://alpha.example.test:1/api", None));
    assert!(base.url_allowed("https://alpha.example.test:65535/api", None));
    for bad_port_url in [
        "https://alpha.example.test:0/api",
        "https://alpha.example.test:65536/api",
        "https://alpha.example.test:99999999/api",
        "https://alpha.example.test:/api",
        "https://alpha.example.test:0443/api",
        "https://alpha.example.test:abc/api",
        "https://alpha.example.test:443:443/api",
    ] {
        assert!(
            !base.url_allowed(bad_port_url, None),
            "should reject {bad_port_url}"
        );
    }
}

#[test]
fn manifest_rejects_unallowlisted_settings_host_and_mismatched_fixed_default() {
    let mut no_host_tpl = support::sample_manifest_with_mode(
        "selfhost",
        "git.example.test",
        ProviderCategory::CodeHost,
        HostMode::Configurable,
    );
    no_host_tpl.host_allowlist_templates = vec!["*.sentry.io".to_owned()];
    assert!(matches!(
        no_host_tpl.validate(),
        Err(RegistryValidationError::InvalidField {
            field: "setup_methods.settings_page.url_template",
            ..
        })
    ));

    let mut with_port = support::sample_manifest_with_mode(
        "selfhost",
        "git.example.test",
        ProviderCategory::CodeHost,
        HostMode::Configurable,
    );
    with_port.setup_methods[0]
        .settings_page
        .as_mut()
        .unwrap()
        .url_template = "https://{host}:8443/settings".to_owned();
    with_port.validate().expect("valid port on {host}");
    with_port.setup_methods[0]
        .settings_page
        .as_mut()
        .unwrap()
        .url_template = "https://{host}:0/settings".to_owned();
    assert!(with_port.validate().is_err());

    let mut mismatched =
        support::sample_manifest("fixed", "api.example.test", ProviderCategory::CodeHost);
    mismatched.host_allowlist_templates = vec!["other.example.test".to_owned()];
    assert!(matches!(
        mismatched.validate(),
        Err(RegistryValidationError::InvalidField {
            field: "host.default_host",
            ..
        })
    ));
}

#[test]
fn manifest_rejects_stray_braces_and_unsafe_input_ids() {
    let base = support::sample_manifest("alpha", "alpha.example.test", ProviderCategory::CodeHost);
    for bad_url in [
        "https://alpha.example.test/tokens}",
        "https://alpha.example.test/a}b/{org}",
        "https://alpha.example.test/{org}}",
        "https://alpha.example.test/{{org}}",
        "https://alpha.example.test/{org",
        "https://alpha.example.test:0/tokens",
        "https://alpha.example.test:99999/tokens",
    ] {
        let mut m = base.clone();
        m.setup_methods[0]
            .settings_page
            .as_mut()
            .unwrap()
            .url_template = bad_url.to_owned();
        assert!(m.validate().is_err(), "should reject {bad_url}");
    }

    for bad_id in ["{bad}", "bad}id", "bad id", "-bad", "bad\nid", ""] {
        let mut m = base.clone();
        m.setup_methods[0].inputs[0].id = bad_id.to_owned();
        m.setup_methods[0].settings_page = None;
        assert!(matches!(
            m.validate(),
            Err(RegistryValidationError::InvalidField {
                field: "setup_methods.inputs.id",
                ..
            })
        ));
    }
}

#[test]
fn manifest_validates_semver_capabilities_and_expiry_note() {
    let base = support::sample_manifest("alpha", "alpha.example.test", ProviderCategory::CodeHost);
    for ok_ver in ["1.0.0", "1.2.3-rc.1", "1.2.3-beta.1+build.42", "1.2.3+001"] {
        let mut m = base.clone();
        m.adapter_version = ok_ver.to_owned();
        m.validate()
            .unwrap_or_else(|e| panic!("{ok_ver} failed: {e}"));
    }
    for bad_ver in [
        "1.0.0-",
        "1.0.0+",
        "1.0.0-\n\x00",
        "1.0.0-rc..1",
        "1.0.0-alpha.01",
        "01.0.0",
        "1.0.0+a+b",
    ] {
        let mut m = base.clone();
        m.adapter_version = bad_ver.to_owned();
        assert!(m.validate().is_err(), "should reject semver {bad_ver:?}");
    }

    let mut reopen_no_close = base.clone();
    reopen_no_close.capabilities.close = false;
    reopen_no_close.capabilities.close_not_planned = false;
    reopen_no_close.capabilities.reopen = true;
    assert!(matches!(
        reopen_no_close.validate(),
        Err(RegistryValidationError::InvalidField {
            field: "capabilities.reopen",
            ..
        })
    ));

    let mut unresolve_no_resolve = base.clone();
    unresolve_no_resolve.capabilities.resolve = false;
    unresolve_no_resolve.capabilities.unresolve = true;
    assert!(matches!(
        unresolve_no_resolve.validate(),
        Err(RegistryValidationError::InvalidField {
            field: "capabilities.unresolve",
            ..
        })
    ));

    for bad_note in ["", "   ", "Expires\nin 90 days", "bad\x00note"] {
        let mut m = base.clone();
        m.setup_methods[0].expiry_note = Some(bad_note.to_owned());
        assert!(matches!(
            m.validate(),
            Err(RegistryValidationError::InvalidField {
                field: "setup_methods.expiry_note",
                ..
            })
        ));
    }

    // Exercise build_fake_and_scenario reference so shared support module stays warning-free.
    let (_fake, _scenario) =
        support::build_fake_and_scenario("alpha", "alpha.example.test", ProviderCategory::CodeHost);
}
