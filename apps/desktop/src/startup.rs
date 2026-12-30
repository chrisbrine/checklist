// Connection recovery is native, before loading a page or dispatching a write.
#[cfg(checklist_mac_bundle)]
use crate::auth;
use crate::{
    Args, DesktopScope, Directory, Pair, Session, authenticate, prepare, state, workspace,
};
use anyhow::{Context, Result};
use std::{path::PathBuf, sync::Arc};

fn noninteractive(args: &Args) -> bool {
    args.smoke_test
        || args.pending
        || args.retry.is_some()
        || args.fingerprint
        || args.approval_id.is_some()
}

pub fn connect(
    rt: &tokio::runtime::Runtime,
    args: &Args,
    origin: Option<String>,
    roots: Option<String>,
    pair: Option<Pair>,
) -> Result<Option<(Session, PathBuf, DesktopScope)>> {
    let mut pair = pair;
    let mut connect = || {
        let Some((mut session, profile)) = prepare(args, origin.clone(), roots.clone())? else {
            return Ok(None);
        };
        rt.block_on(authenticate(args, &mut session, pair.take()))?;
        let scope = rt.block_on(workspace(&session))?;
        Ok(Some((session, profile, scope)))
    };
    if noninteractive(args) {
        connect()
    } else {
        Ok(retry(connect, prompt)?.flatten())
    }
}

pub fn directory(args: &Args) -> Result<(Arc<Directory>, PathBuf, std::fs::File)> {
    let profile = state::profile(args.smoke_test)?;
    // The signed app never shares private state with the standalone shell.
    #[cfg(checklist_mac_bundle)]
    let profile = profile.join("org.checklist.app");
    let dir = Arc::new(Directory::open(profile.clone())?);
    let lock = dir.lock().context("desktop profile already in use")?;
    #[cfg(checklist_mac_bundle)]
    let profile = if args.isolated_key() {
        profile
    } else {
        auth::mac::pairing::profile(profile, args.fixture_ca.is_some())?
    };
    #[cfg(checklist_mac_bundle)]
    let dir = if dir.path == profile {
        dir
    } else {
        Arc::new(Directory::open(profile.clone())?)
    };
    Ok((dir, profile, lock))
}

use rfd::{MessageButtons, MessageDialog, MessageDialogResult};

pub enum Decision {
    Retry,
    Cancel,
    #[cfg(checklist_mac_bundle)]
    Replace,
}

pub fn retry<T>(
    mut connect: impl FnMut() -> Result<T>,
    mut decide: impl FnMut(&anyhow::Error) -> Decision,
) -> Result<Option<T>> {
    loop {
        match connect() {
            Ok(value) => return Ok(Some(value)),
            Err(error) => match decide(&error) {
                Decision::Cancel => return Ok(None),
                Decision::Retry => continue,
                #[cfg(checklist_mac_bundle)]
                Decision::Replace => crate::auth::mac::pairing::reset()?,
            },
        }
    }
}

fn dialog(message: &str, buttons: MessageButtons) -> MessageDialogResult {
    MessageDialog::new()
        .set_title("Connect Checklist")
        .set_description(message)
        .set_buttons(buttons)
        .show()
}

pub fn prompt(error: &anyhow::Error) -> Decision {
    let offline = error.chain().any(|e| {
        e.downcast_ref::<reqwest::Error>()
            .is_some_and(|e| e.is_connect() || e.is_timeout())
    });
    let message = if offline {
        "Checklist is offline. Check the connection, then retry. Saved drafts and pending commands stay on this device."
    } else {
        "Checklist could not open this workspace. Check server access and unlock your device, then retry. Saved work is unchanged."
    };
    #[cfg(checklist_mac_bundle)]
    if !offline && replaceable(error) {
        let buttons = MessageButtons::YesNoCancelCustom(
            "Retry".into(),
            "Pair again…".into(),
            "Cancel".into(),
        );
        return match dialog(message, buttons).to_string().as_str() {
            "Retry" | "Yes" => Decision::Retry,
            "Pair again…" | "No" => confirm(),
            _ => Decision::Cancel,
        };
    }
    if dialog(message, MessageButtons::OkCancel) == MessageDialogResult::Ok {
        Decision::Retry
    } else {
        Decision::Cancel
    }
}

#[cfg(checklist_mac_bundle)]
fn replaceable(error: &anyhow::Error) -> bool {
    error.chain().any(|err| {
        matches!(
            err.downcast_ref::<checklist_desktop_core::DesktopError>(),
            Some(checklist_desktop_core::DesktopError::KeyStore(_))
        ) || matches!(
            err.downcast_ref::<checklist_client_transport::Error>(),
            Some(checklist_client_transport::Error::Http(
                reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN
            ))
        )
    })
}

#[cfg(checklist_mac_bundle)]
fn confirm() -> Decision {
    let text = "Only pair again if the hardware key is lost or revoked. Your previous profile and unsent work will remain separate. You will need a new owner approval. Continue?";
    if dialog(text, MessageButtons::YesNo) == MessageDialogResult::Yes {
        Decision::Replace
    } else {
        Decision::Cancel
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn offline_retry_and_cancel_never_submit_or_clear_saved_work() {
        let mut attempts = 0;
        let connect = || {
            attempts += 1;
            anyhow::ensure!(attempts > 1, "offline");
            Ok("connected")
        };
        assert_eq!(
            retry(connect, |_| Decision::Retry).unwrap(),
            Some("connected")
        );
        assert_eq!(attempts, 2);
        assert!(
            retry::<()>(|| anyhow::bail!("offline"), |_| Decision::Cancel)
                .unwrap()
                .is_none()
        );
    }
}
