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
}
