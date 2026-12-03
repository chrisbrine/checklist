use super::*;
pub(super) async fn selected(
    db: &mut PgConnection,
    round: &Record,
    args: &Value,
    auth: &Admission,
    key: &ring::aead::LessSafeKey,
    context: (&Value, &staged::Window<'_>),
) -> Result<Selected, Fault> {
    let (observed, staged_window) = context;
    let selected = if let Some(value) = args.get("selection") {
        match publication_selection(value).map_err(rule)? {
            PublicationSelection::Complete {
                item_count,
                digest,
                window,
            } => {
                let ceiling = match window {
                    Some(token) => {
                        page::unseal(
                            key,
                            &complete_scope(auth, round, &observed["observed_context_token"]),
                            &token,
                        )?
                        .0
                    }
                    None => ceiling(db, round).await?,
                };
                Selected::Complete {
                    item_count,
                    digest,
                    ceiling,
                }
            }
            PublicationSelection::Staged { staged } => {
                let state = staged_window.admitted(&staged)?;
                if observed["observed_context_token"] != state.observed {
                    return Err(rule("MEDIA_CONTEXT_CHANGED"));
                }
                Selected::Staged(state)
            }
        }
    } else {
        let mut requested = selections(args).map_err(rule)?;
        requested.sort_unstable_by(|a, b| a.item_id.cmp(&b.item_id));
        Selected::Explicit(requested)
    };
    Ok(selected)
}
pub(super) async fn selection_count(
    db: &mut PgConnection,
    round: &Record,
    selected: &Selected,
) -> Result<u64, Fault> {
    let count = match selected {
        Selected::Explicit(requested) => {
            let ids = requested.iter().map(|item| item.item_id.as_str()).collect();
            check_intakes(db, round, Coverage::Explicit(&ids)).await?;
            requested.len() as u64
        }
        Selected::Complete { item_count, .. } => *item_count,
        Selected::Staged(state) => state.item_count,
    };
    Ok(count)
}
pub(super) async fn publish(
    db: &mut PgConnection,
    publication: &mut Publication<'_>,
    manifest: &mut Manifest,
    selected: Selected,
    staged_window: &staged::Window<'_>,
    count: u64,
) -> Result<(), Fault> {
    match selected {
        Selected::Explicit(entries) => explicit(db, publication, manifest, entries).await?,
        Selected::Complete {
            item_count,
            digest,
            ceiling,
        } => complete(db, publication, manifest, (item_count, digest, ceiling)).await?,
        Selected::Staged(state) => {
            staged(db, publication, manifest, staged_window, state, count).await?
        }
    }
    Ok(())
}
async fn explicit(
    db: &mut PgConnection,
    publication: &mut Publication<'_>,
    manifest: &mut Manifest,
    requested: Vec<Selection>,
) -> Result<(), Fault> {
    let auth = publication.auth;
    for entry in requested {
        let member = publication.publish_selected_item(db, &entry).await?;
        manifest.push(db, member, auth).await?;
    }
    Ok(())
}
async fn complete(
    db: &mut PgConnection,
    publication: &mut Publication<'_>,
    manifest: &mut Manifest,
    selected: (u64, String, i64),
) -> Result<(), Fault> {
    let (item_count, digest, ceiling) = selected;
    let mut after = String::new();
    let mut commitment = Commitment::new();
    loop {
        let ids = item_ids(db, publication.round, ceiling, &after, MAX_PAGE).await?;
        if ids.is_empty() {
            break;
        }
        for (id, _) in ids {
            publish_complete_item(db, publication, manifest, &id, &mut commitment, item_count)
                .await?;
            after = id;
        }
    }
    if commitment.item_count != item_count || commitment.digest() != digest {
        return Err(rule("MEDIA_BASIS_CHANGED"));
    }
    check_intakes(
        db,
        publication.round,
        Coverage::Manifest(publication.manifest_id),
    )
    .await?;
    Ok(())
}
async fn publish_complete_item(
    db: &mut PgConnection,
    publication: &mut Publication<'_>,
    manifest: &mut Manifest,
    id: &str,
    commitment: &mut Commitment,
    item_count: u64,
) -> Result<(), Fault> {
    let auth = publication.auth;
    if let Some(member) = publication
        .publish_item(db, id, None, Some(&mut *commitment))
        .await?
    {
        if commitment.item_count > item_count {
            return Err(rule("MEDIA_BASIS_CHANGED"));
        }
        manifest.push(db, member, auth).await?;
    }
    Ok(())
}
async fn staged(
    db: &mut PgConnection,
    publication: &mut Publication<'_>,
    manifest: &mut Manifest,
    staged_window: &staged::Window<'_>,
    state: staged::Staged,
    count: u64,
) -> Result<(), Fault> {
    let auth = publication.auth;
    let mut published = 0;
    for ordinal in 0..state.pages {
        for entry in staged_window.load(db, &state, ordinal).await? {
            let member = publication.publish_selected_item(db, &entry).await?;
            manifest.push(db, member, auth).await?;
            published += 1;
        }
    }
    if published != count {
        return Err(rule("CANONICAL_RECORD_INVALID"));
    }
    check_intakes(
        db,
        publication.round,
        Coverage::Manifest(publication.manifest_id),
    )
    .await?;
    Ok(())
}
pub(super) async fn finish(
    db: &mut PgConnection,
    mut round: Record,
    manifest: Manifest,
    auth: &Admission,
    count: u64,
) -> Result<Value, Fault> {
    let manifest = manifest.finish(db, auth).await?;
    round.body["manifest_id"] = json!(manifest.id());
    round.body["state"] = json!("open");
    if !auth.owner {
        round.body["published_by"] = json!({"actor":auth.principal,"actor_kind":"agent",
            "session_id":auth.issuer,"origin":"agent_mcp"});
    }
    round.append_reference(&manifest)?;
    media::replace_head(db, &mut round).await?;
    let (mut result, _) = compact_round(db, &round, auth).await?;
    result["manifest"] =
        json!({"id":manifest.id(),"digest":manifest.body["digest"],"item_count":count});
    Ok(result)
}
