use super::*;
pub(in crate::work) async fn validate(
    db: &mut PgConnection,
    work: &Work<'_>,
    candidate: &Attempt,
    scopes: &Scopes,
    file_exemptions: &BTreeSet<String>,
) -> Result<()> {
    for (storage, paths) in writable_namespaces(scopes) {
        let candidates = candidate_paths(db, storage, &paths).await?;
        validate_paths(db, work, candidate, &paths, file_exemptions, candidates).await?;
    }
    validate_lanes(db, work, candidate, scopes).await
}
fn writable_namespaces(scopes: &Scopes) -> BTreeMap<&str, Vec<&FileScope>> {
    let mut by_namespace = BTreeMap::<&str, Vec<&FileScope>>::new();
    for scope in scopes
        .files
        .iter()
        .filter(|file| file.access == Access::Write)
    {
        by_namespace
            .entry(&scope.storage_id)
            .or_default()
            .push(scope);
    }

    by_namespace
}
async fn candidate_paths(
    db: &mut PgConnection,
    storage: &str,
    scopes: &[&FileScope],
) -> Result<Vec<CandidatePath>> {
    // Hashes select a small index candidate set. The final comparison
    // verifies active rows and literal component boundaries.
    let exact: Vec<Vec<u8>> = scopes
        .iter()
        .map(|scope| attempts::path_hash(&scope.canonical_path))
        .collect();
    let ancestors: BTreeSet<Vec<u8>> = scopes
        .iter()
        .flat_map(|scope| {
            let path = scope.canonical_path.as_str();
            std::iter::once("/")
                .chain(
                    path.match_indices('/')
                        .skip(1)
                        .map(|(index, _)| &path[..index]),
                )
                .chain(std::iter::once(path))
                .map(attempts::path_hash)
        })
        .collect();
    let ancestors: Vec<_> = ancestors.into_iter().collect();
    let candidates: Vec<CandidatePath> = sqlx::query_as(
            "SELECT r.project_id::text AS project,r.attempt_id::text AS attempt,r.canonical_path
               FROM checklist.reservations r
              WHERE r.storage_id=$1 AND r.path_digest=ANY($2::bytea[])
                AND r.scope_kind='file' AND r.permission='write' AND r.released_at IS NULL
             UNION
             SELECT hit.project_id,hit.attempt_id,hit.canonical_path
               FROM checklist.reservation_path_prefixes p
               CROSS JOIN LATERAL (
                 SELECT r.project_id::text,r.attempt_id::text,r.canonical_path
                   FROM checklist.reservations r
                  WHERE r.project_id=p.project_id AND r.attempt_id=p.attempt_id AND r.ordinal=p.ordinal
                    AND r.storage_id=$1 AND r.scope_kind='file' AND r.permission='write' AND r.released_at IS NULL
                  OFFSET 0
               ) hit
              WHERE p.storage_id=$1 AND p.prefix_digest=ANY($3::bytea[])
             ORDER BY project,attempt,canonical_path",
        ).bind(storage).bind(ancestors).bind(exact).fetch_all(&mut *db).await?;

    Ok(candidates)
}
async fn validate_paths(
    db: &mut PgConnection,
    work: &Work<'_>,
    candidate: &Attempt,
    scopes: &[&FileScope],
    file_exemptions: &BTreeSet<String>,
    candidates: Vec<CandidatePath>,
) -> Result<()> {
    for other in candidates {
        if other.project == work.project
            && (other.attempt == candidate.id || file_exemptions.contains(&other.attempt))
        {
            continue;
        }
        let mut shared_paths = scopes
            .iter()
            .filter(|scope| overlaps(&scope.canonical_path, &other.canonical_path));
        let Some(first) = shared_paths.next() else {
            continue;
        };
        let Some(writer) = active_writer(db, &other).await? else {
            continue;
        };
        check_shared_scopes(
            db,
            work,
            candidate,
            &writer,
            std::iter::once(*first).chain(shared_paths.copied()),
        )
        .await?;
    }

    Ok(())
}

async fn check_shared_scopes<'a>(
    db: &mut PgConnection,
    work: &Work<'_>,
    candidate: &Attempt,
    writer: &Writer,
    scopes: impl Iterator<Item = &'a FileScope>,
) -> Result<()> {
    for scope in scopes {
        if !shares_frozen(db, work, candidate, scope, writer).await? {
            return Err(conflict(work, candidate, scope, writer));
        }
    }
    Ok(())
}
async fn validate_lanes(
    db: &mut PgConnection,
    work: &Work<'_>,
    candidate: &Attempt,
    scopes: &Scopes,
) -> Result<()> {
    let parent = match &candidate.parent {
        Some(parent) => Some(attempts::scopes(db, work.project, parent, false).await?),
        None => None,
    };
    for lane in &scopes.lanes {
        let capacity = match &parent {
            Some(scopes) => i64::from(scopes.units(&lane.lane_id)),
            None => work.settings["policy"]["lane_capacities"][&lane.lane_id]
                .as_i64()
                .unwrap_or(1),
        };
        let (used, bad_parent): (i64, bool) = sqlx::query_as(
            "SELECT COALESCE(sum(r.units) FILTER (WHERE a.parent_attempt_id IS NOT DISTINCT FROM $3),0),
             COALESCE(bool_or(r.parent_attempt_id IS DISTINCT FROM a.parent_attempt_id),false)
             FROM checklist.reservations r JOIN checklist.attempts a ON a.project_id=r.project_id AND a.id=r.attempt_id
             WHERE r.project_id=$1 AND r.lane_id=$2 AND (r.parent_attempt_id IS NOT DISTINCT FROM $3
                OR a.parent_attempt_id IS NOT DISTINCT FROM $3)
               AND r.scope_kind='lane' AND r.released_at IS NULL AND a.state='active' AND a.id<>$4",
        ).bind(work.project).bind(&lane.lane_id).bind(&candidate.parent).bind(&candidate.id)
          .fetch_one(&mut *db).await?;
        if bad_parent {
            return Err(Error::Conflict.into());
        }
        if capacity < used + i64::from(lane.units) {
            return Err(Fault::Rule("LANE_FULL", json!({"lane_id":lane.lane_id})));
        }
    }

    Ok(())
}
