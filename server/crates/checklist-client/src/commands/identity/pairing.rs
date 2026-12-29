use super::*;
use checklist_client_transport::command::canonical_id;
use checklist_domain::identity::decode_secret;

impl Machine {
    /// Pair with a code supplied on the trusted supervisor's private channel.
    /// `before_finish` records the exact finish command before a request could consume
    /// the one-use code.
    /// Failures before this fence cannot have activated the machine.
    pub async fn pair_fenced(
        server: Server,
        installation: Installation,
        key: Attestor,
        approval_id: &str,
        code: &str,
        before_finish: impl FnOnce(Uuid) -> Result<(), Error>,
    ) -> Result<Self, Error> {
        let approval = canonical_id(approval_id)?;
        decode_secret::<32>(code).map_err(|_| Error::Invalid("invalid machine pairing code"))?;
        let payload = json!({"approval_id":approval, "code":code, "public_key":key.public_key()});
        let start = server.request(
            Method::POST,
            &["v1", "auth", "machines", "pair", "challenge"],
        );
        let challenge: Challenge = read_success(with_json(start, &payload)?).await?;
        check_challenge(
            &server,
            installation,
            &challenge,
            "machine_pair",
            "POST /v1/auth/machines/pair",
        )?;
        if challenge.approval_id != Some(approval) {
            return Err(Error::Protocol("machine pairing approval mismatch"));
        }
        let challenge_id = challenge.envelope.challenge_id;
        let (issuer, generation) = (
            challenge.envelope.issuer_id.clone(),
            challenge.envelope.issuer_generation.clone(),
        );
        let (command_id, signature) = key.sign(challenge.envelope)?;
        let mut payload = payload;
        payload["challenge_id"] = json!(challenge_id);
        payload["command_id"] = json!(command_id);
        payload["signature"] = json!(signature);
        let finish = with_json(
            server.request(Method::POST, &["v1", "auth", "machines", "pair"]),
            &payload,
        )?;
        before_finish(command_id)?;
        let credentials: Credentials = read_success(finish).await?;
        credentials.validate(Audience::Machine, Some((&issuer, &generation)))?;
        Ok(Self {
            server,
            installation,
            key,
            credentials: Some(credentials),
            host: None,
        })
    }

    /// Resume credentials restored by a trusted supervisor for the same installation.
    pub fn resume(
        server: Server,
        credential_origin: &str,
        installation: Installation,
        key: Attestor,
        credentials: Value,
    ) -> Result<Self, Error> {
        server.check_origin(credential_origin)?;
        let credentials: Credentials = serde_json::from_value(credentials)
            .map_err(|_| Error::Invalid("invalid machine enrollment"))?;
        credentials.validate(Audience::Machine, None)?;
        Ok(Self {
            server,
            installation,
            key,
            credentials: Some(credentials),
            host: None,
        })
    }

    /// Validate persisted machine credentials against `expected_origin` using the exact
    /// canonical `Credentials::validate` bearer contract and trailing-slash origin normalization,
    /// without constructing a `Server` or `Machine`.
    pub fn validate_stored(
        expected_origin: &str,
        credential_origin: &str,
        credentials: Value,
    ) -> Result<Value, Error> {
        if expected_origin.trim_end_matches('/') != credential_origin.trim_end_matches('/') {
            return Err(Error::Invalid("credential belongs to a different origin"));
        }
        let parsed: Credentials = serde_json::from_value(credentials.clone())
            .map_err(|_| Error::Invalid("invalid machine enrollment"))?;
        parsed.validate(Audience::Machine, None)?;
        Ok(credentials)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(audience: &str, kind: &str, id: &str, byte: u8) -> String {
        format!("{audience}.{kind}.{id}.{}", encode_secret(&[byte; 32]))
    }

    #[test]
    fn validate_stored_enforces_canonical_bearer_and_normalized_origin() {
        let origin = "https://checklist.example.test";
        let id = Uuid::from_u128(0x0a0b).to_string();
        let valid = json!({
            "issuer_id": "issuer-1",
            "issuer_generation": "3",
            "audience": "machine",
            "access_token": token("machine", "access", &id, 1),
            "refresh_token": token("machine", "refresh", &id, 2),
            "expires_in": 300
        });
        assert_eq!(
            Machine::validate_stored(origin, origin, valid.clone()).unwrap(),
            valid
        );
        assert_eq!(
            Machine::validate_stored(&format!("{origin}/"), origin, valid.clone()).unwrap(),
            valid
        );
        assert_eq!(
            Machine::validate_stored(origin, &format!("{origin}/"), valid.clone()).unwrap(),
            valid
        );
        assert!(Machine::validate_stored(origin, "https://other.test", valid.clone()).is_err());

        for (field, bad) in [
            ("access_token", "sample-access".to_owned()),
            ("access_token", token("agent", "access", &id, 1)),
            ("access_token", token("machine", "refresh", &id, 1)),
            ("access_token", format!("machine.access.{id}.short")),
            ("refresh_token", token("machine", "access", &id, 2)),
            (
                "refresh_token",
                format!(
                    "machine.refresh.{}.{}",
                    id.to_uppercase(),
                    encode_secret(&[2; 32])
                ),
            ),
        ] {
            let mut malformed = valid.clone();
            malformed[field] = json!(bad);
            assert!(
                Machine::validate_stored(origin, origin, malformed).is_err(),
                "{field} should reject {bad}"
            );
        }
    }
}
