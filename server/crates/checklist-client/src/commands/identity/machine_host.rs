use super::*;
use crate::commands::{Attestor, Installation, MachinePlatform, Server, encode_secret};
use crate::transport::Trust;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::json;
use uuid::Uuid;

#[test]
fn machine_host_header_encodes_the_utf8_report_as_unpadded_base64url() {
    let report = json!({
        "computer_id": Uuid::new_v4(), "name": "Ordi de Léa", "platform": "macos"
    });
    let host = serde_json::from_value(report.clone()).unwrap();
    let header = host_header(&host).unwrap();
    assert!(header.is_sensitive());
    let bytes = URL_SAFE_NO_PAD.decode(header.as_bytes()).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
        report
    );
}

#[test]
fn machine_host_header_rejects_invalid_ids_and_display_names() {
    let mut host = MachineHost {
        computer_id: Uuid::nil(),
        name: "Adama".into(),
        platform: MachinePlatform::Macos,
    };
    assert!(host_header(&host).is_err());
    host.computer_id = Uuid::new_v4();
    host.name = "Adama\n".into();
    assert!(host_header(&host).is_err());
}

#[test]
fn machine_host_header_on_project_setup_enrollment() {
    let origin = "https://fixture.test";
    let key = Attestor::generate_key().unwrap();
    let secret = encode_secret(&[0; 32]);
    let mut machine = Machine::resume(
        Server::new(origin, Trust::Platform).unwrap(),
        origin,
        Installation {
            server_id: Uuid::new_v4(),
            incarnation: Uuid::new_v4(),
        },
        Attestor::from_pkcs8(&key).unwrap(),
        json!({
            "issuer_id":"fixture-machine", "issuer_generation":"1", "audience":"machine",
            "access_token":format!("machine.access.{}.{secret}", Uuid::new_v4()),
            "refresh_token":format!("machine.refresh.{}.{secret}", Uuid::new_v4()),
            "expires_in":60,
        }),
    )
    .unwrap();
    let body = json!({"setup":{}, "arguments":{"name":"fixture"}});
    let before = machine.agent_enrollment(&body).unwrap().build().unwrap();
    assert!(!before.headers().contains_key(HOST_HEADER));
    let host = MachineHost {
        computer_id: Uuid::new_v4(),
        name: "Nalgrove".into(),
        platform: MachinePlatform::Linux,
    };
    machine.set_host(Some(&host)).unwrap();
    let request = machine.agent_enrollment(&body).unwrap().build().unwrap();
    assert_eq!(request.url().path(), "/v1/auth/agents/enroll");
    assert_eq!(request.headers()[HOST_HEADER], host_header(&host).unwrap());
}
