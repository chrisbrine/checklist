// A vault belongs to one authenticated native Session. Refresh keeps it alive.
// Reopening a profile requires explicit owner recovery. Neither the page nor
// the durable replay journal holds an attempt credential.
use super::{Intent, Records};
use anyhow::{Context, Result, ensure};
use checklist_desktop_core::TransportReply;
use checklist_domain::identity::Digest;
use serde_json::{Value, json};
use std::{borrow::Cow, collections::BTreeMap, sync::Mutex};
use uuid::Uuid;
use zeroize::Zeroizing;

type Key = (String, String);
struct Claim {
    task: String,
    token: Zeroizing<String>,
}
#[derive(Default)]
pub(crate) struct Vault(Mutex<BTreeMap<Key, Claim>>);

fn text<'a>(data: &'a Value, key: &str) -> Result<&'a str> {
    data[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("missing claim identity")
}

// The page has a local correlation ID. The server verifies recovery against
// the original admission ID, including after a desktop restart.
pub(super) fn original(intent: &mut Intent, rows: &Records) -> Result<()> {
    if intent.route != "work_claim_recover" {
        return Ok(());
    }
    let raw = text(&intent.args, "original_command_id")?.parse::<Uuid>()?;
    let Some(original) = rows.get(&raw) else {
        return Ok(());
    };
    ensure!(
        original.intent.route == "work_claim"
            && original.intent.project == intent.project
            && original.intent.args["task_id"] == intent.args["task_id"],
        "wrong original claim"
    );
    if let Some(receipt) = &original.receipt {
        let page: Value =
            serde_json::from_str(receipt.body.as_deref().context("missing claim receipt")?)?;
        ensure!(
            page["status"] == "succeeded" && page["result"]["id"] == intent.args["attempt_id"],
            "different attempt"
        );
    }
    intent.args["original_command_id"] = json!(original.command);
    Ok(())
}

fn needs_claim(intent: &Intent) -> bool {
    match intent.route.as_str() {
        "work_checkpoint" | "work_submit" | "work_release" | "work_scope_adjust" => true,
        "policy_acknowledge" => intent.args.get("attempt_id").is_some(),
        _ => false,
    }
}

fn key(intent: &Intent) -> Result<Key> {
    Ok((
        intent.project.clone().context("missing project")?,
        text(&intent.args, "attempt_id")?.into(),
    ))
}

impl Vault {
    fn with_claim<T>(&self, intent: &Intent, use_token: impl FnOnce(&str) -> T) -> Result<T> {
        let key = key(intent)?;
        let vault = self.0.lock().expect("owner claims");
        let claim = vault.get(&key).context("recover the owner claim first")?;
        ensure!(
            intent
                .args
                .get("task_id")
                .is_none_or(|id| *id == claim.task),
            "wrong claim task"
        );
        Ok(use_token(&claim.token))
    }

    pub(super) fn check(&self, intent: &Intent) -> Result<()> {
        if needs_claim(intent) {
            self.with_claim(intent, |_| ())?;
        }
        Ok(())
    }

    pub(super) fn authorize<'a>(&self, intent: &'a Intent) -> Result<Cow<'a, Value>> {
        if !needs_claim(intent) {
            return Ok(Cow::Borrowed(&intent.args));
        }
        self.with_claim(intent, |token| {
            let mut copy = intent.args.clone();
            copy["claim_token"] = json!(token);
            Cow::Owned(copy)
        })
    }

    pub(super) fn receipt(&self, intent: &Intent, reply: &mut TransportReply) -> Result<()> {
        if reply.status != 200 {
            return Ok(());
        }
        match intent.route.as_str() {
            "work_claim" | "work_claim_recover" => {
                let mut page: Value =
                    serde_json::from_str(reply.body.as_deref().context("missing claim")?)?;
                self.capture(intent, &mut page["result"])?;
                reply.body = Some(page.to_string());
            }
            "work_release" | "work_submit" | "work_recover" => {
                self.0.lock().expect("owner claims").remove(&key(intent)?);
            }
            _ => {}
        }
        Ok(())
    }

    fn capture(&self, intent: &Intent, data: &mut Value) -> Result<()> {
        let Some(Value::String(token)) = data
            .as_object_mut()
            .context("invalid attempt")?
            .remove("claim_token")
        else {
            anyhow::bail!("owner claim needs recovery");
        };
        let token = Zeroizing::new(token);
        let project = text(data, "project_id")?;
        let task = text(data, "task_id")?;
        let attempt = text(data, "id")?;
        ensure!(
            intent.project.as_deref() == Some(project) && intent.args["task_id"] == task,
            "wrong claim scope"
        );
        ensure!(
            data["state"] == "active"
                && data["session_id"].is_null()
                && data["parent_attempt_id"].is_null(),
            "not active owner work"
        );
        ensure!(Digest::valid_hex(&token, 64), "invalid claim credential");
        if intent.route == "work_claim_recover" {
            ensure!(
                intent.args["attempt_id"] == attempt,
                "wrong recovered attempt"
            );
        }
        crate::runtime::check_public(data)?;
        let mut vault = self.0.lock().expect("owner claims");
        vault.retain(|(p, _), entry| p != project || entry.task != task);
        vault.insert(
            (project.into(), attempt.into()),
            Claim {
                task: task.into(),
                token,
            },
        );
        Ok(())
    }
}
