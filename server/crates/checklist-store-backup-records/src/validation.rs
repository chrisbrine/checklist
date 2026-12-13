use super::{Selection, restore::RestoreSelection};
use checklist_domain::{
    backup_records::{Method, RestoreArguments, RetentionSettings},
    identity::{Digest, identifier_valid},
};
use checklist_store_core::Error;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

pub fn decode<T: DeserializeOwned>(args: &Value) -> Result<T, Error> {
    serde_json::from_value(args.clone()).map_err(|_| Error::InvalidInput)
}

pub fn restore_args(method: Method, args: &Value) -> Result<RestoreSelection, Error> {
    let input: RestoreArguments = decode(args)?;
    let source = input.source().ok_or(Error::InvalidInput)?;
    let backup = args.get("backup_id");
    let upload = args.get("staged_upload_id");
    match &source {
        checklist_domain::backup_records::RestoreSource::BackupId(_) if upload.is_none() => {}
        checklist_domain::backup_records::RestoreSource::StagedUploadId(id)
            if backup.is_none() && upload == Some(&json!(id)) => {}
        _ => return Err(Error::InvalidInput),
    }
    match method {
        Method::RestorePreview
            if !args
                .as_object()
                .is_some_and(|args| args.contains_key("manifest_sha256")) => {}
        Method::RestoreCreate if input.manifest_sha256.is_some() => {}
        _ => return Err(Error::InvalidInput),
    }
    if input
        .manifest_sha256
        .is_some_and(|digest| args["manifest_sha256"] != digest.to_string())
    {
        return Err(Error::InvalidInput);
    }
    Ok(RestoreSelection {
        source,
        expected_manifest: input.manifest_sha256,
    })
}

fn fields(args: &Value, allowed: &[&str]) -> Result<(), Error> {
    if args
        .as_object()
        .is_some_and(|object| object.keys().all(|key| allowed.contains(&key.as_str())))
    {
        Ok(())
    } else {
        Err(Error::InvalidInput)
    }
}

pub fn id<'a>(args: &'a Value, name: &str) -> Result<&'a str, Error> {
    args[name]
        .as_str()
        .filter(|value| identifier_valid(value))
        .ok_or(Error::InvalidInput)
}

fn digest(args: &Value) -> Result<Digest, Error> {
    let raw = args["preview_sha256"].as_str().ok_or(Error::InvalidInput)?;
    let digest: Digest = decode(&args["preview_sha256"])?;
    if raw != digest.to_string() {
        return Err(Error::InvalidInput);
    }
    Ok(digest)
}

pub fn flag(args: &Value, key: &str) -> Result<bool, Error> {
    args.get(key).map_or(Ok(false), |value| {
        value.as_bool().ok_or(Error::InvalidInput)
    })
}

pub fn validate(method: Method, args: &Value) -> Result<(), Error> {
    match method {
        Method::Create => {
            fields(args, &["qualification_name", "reason"])?;
            if args
                .get("reason")
                .is_some_and(|v| v.as_str().is_none_or(|text| text.len() > 2000))
                || args.get("qualification_name").is_some_and(|v| {
                    v.as_str().is_none_or(|name| {
                        name.is_empty()
                            || name.len() > 64
                            || !name
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                    })
                })
            {
                return Err(Error::InvalidInput);
            }
        }
        Method::Pin => {
            fields(args, &["backup_id", "pinned", "retire_upgrade_protection"])?;
            id(args, "backup_id")?;
            let pinned = args["pinned"].as_bool().ok_or(Error::InvalidInput)?;
            if flag(args, "retire_upgrade_protection")? && pinned {
                return Err(Error::InvalidInput);
            }
        }
        Method::RetentionSet => {
            if !decode::<RetentionSettings>(args)?.valid() {
                return Err(Error::InvalidInput);
            }
        }
        Method::ApplyAnswer => {
            fields(args, &["request_id", "response_id"])?;
            id(args, "request_id")?;
            id(args, "response_id")?;
        }
        Method::RestorePreview | Method::RestoreCreate => {
            restore_args(method, args)?;
        }
        Method::Prune
        | Method::PrunePreview
        | Method::IncompleteRetire
        | Method::IncompletePreview => {
            prune_args(method, args)?;
        }
        Method::RetentionStatus | Method::RetentionGet => return Err(Error::InvalidInput),
    }
    Ok(())
}

pub fn prune_args(method: Method, args: &Value) -> Result<(Selection, Option<Digest>), Error> {
    let selection = match method {
        Method::Prune | Method::PrunePreview => {
            if flag(args, "include_unrecorded")? {
                Selection::IncludeIncomplete
            } else {
                Selection::Complete
            }
        }
        Method::IncompleteRetire | Method::IncompletePreview => Selection::IncompleteOnly,
        _ => return Err(Error::InvalidInput),
    };
    let reviewed = match method {
        Method::Prune => {
            fields(args, &["preview_sha256", "include_unrecorded"])?;
            Some(digest(args)?)
        }
        Method::PrunePreview => {
            fields(args, &["include_unrecorded"])?;
            None
        }
        Method::IncompleteRetire => {
            fields(args, &["preview_sha256"])?;
            Some(digest(args)?)
        }
        Method::IncompletePreview => {
            fields(args, &[])?;
            None
        }
        _ => return Err(Error::InvalidInput),
    };
    Ok((selection, reviewed))
}

pub fn retirement_method(name: &str) -> Result<Method, Error> {
    match name {
        "backup_prune_preview" => Ok(Method::PrunePreview),
        "backup_incomplete_preview" => Ok(Method::IncompletePreview),
        "backup_prune" => Ok(Method::Prune),
        "backup_incomplete_retire" => Ok(Method::IncompleteRetire),
        _ => Err(Error::NotFound),
    }
}
