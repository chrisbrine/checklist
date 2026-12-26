use crate::examples_verify::RootCandidate;
use checklist_store_core::Error;
use checklist_store_media_authoring::{
    canonical::ManifestDigest,
    manifest::{append_manifest_members, check_manifest_page, manifest_header_counts},
    targets::remaining_borrowed,
};
use futures_util::TryStreamExt;
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::{BTreeSet, HashMap};

type ManifestKey = (String, String);

#[derive(sqlx::FromRow)]
struct ManifestPageRow {
    round_id: String,
    manifest_id: String,
    ordinal: Option<i64>,
    body: Value,
}

#[derive(sqlx::FromRow)]
struct KindBodyRow {
    kind: String,
    id: String,
    body: Value,
}

struct ManifestCheck {
    total: u64,
    pages: u64,
    expected_digest: String,
    hash: ManifestDigest,
    next_ordinal: u64,
    last_item: String,
    failed: bool,
    matched_members: HashMap<String, Value>,
}

impl ManifestCheck {
    fn start(body: &Value) -> Option<Self> {
        let round_id = body["round_id"].as_str()?;
        let _manifest_id = body["id"].as_str()?;
        let type_rev = body["type_revision_id"].as_str()?;
        let context_id = body["context_id"].as_str()?;
        let expected_digest = body["digest"].as_str()?.to_owned();
        let (total, pages) = manifest_header_counts(body).ok()?;
        let hash = ManifestDigest::new(round_id, type_rev, context_id, total);
        Some(Self {
            total,
            pages,
            expected_digest,
            hash,
            next_ordinal: 0,
            last_item: String::new(),
            failed: false,
            matched_members: HashMap::new(),
        })
    }

    fn verify_inline(&mut self, body: &Value, wanted_items: &BTreeSet<String>) {
        let Some(items) = body["items"].as_array() else {
            self.failed = true;
            return;
        };
        if append_manifest_members(items, &mut self.last_item, &mut self.hash).is_err() {
            self.failed = true;
            return;
        }
        record_wanted(items, wanted_items, &mut self.matched_members);
    }

    fn feed_page(
        &mut self,
        ordinal: Option<i64>,
        page_body: &Value,
        wanted_items: &BTreeSet<String>,
    ) {
        if self.failed
            || self.next_ordinal >= self.pages
            || ordinal != Some(self.next_ordinal as i64)
        {
            self.failed = true;
            return;
        }
        let Ok(members) = check_manifest_page(page_body, self.total, self.next_ordinal) else {
            self.failed = true;
            return;
        };
        if append_manifest_members(members, &mut self.last_item, &mut self.hash).is_err() {
            self.failed = true;
            return;
        }
        record_wanted(members, wanted_items, &mut self.matched_members);
        self.next_ordinal += 1;
    }

    fn finish(self) -> Option<HashMap<String, Value>> {
        if self.failed || self.next_ordinal != self.pages {
            return None;
        }
        (self.hash.finish() == self.expected_digest).then_some(self.matched_members)
    }
}

fn record_wanted(
    members: &[Value],
    wanted: &BTreeSet<String>,
    matched: &mut HashMap<String, Value>,
) {
    for member in members {
        if let Some(item_id) = member["item_id"].as_str()
            && wanted.contains(item_id)
        {
            matched.insert(item_id.to_owned(), member.clone());
        }
    }
}

struct PendingManifests {
    wanted: HashMap<ManifestKey, BTreeSet<String>>,
    inline: HashMap<ManifestKey, (ManifestCheck, Value)>,
    paged: HashMap<ManifestKey, ManifestCheck>,
}

pub(crate) async fn verify_manifests_streamed(
    db: &mut PgConnection,
    project: &str,
    roots: &[RootCandidate],
) -> Result<HashMap<ManifestKey, HashMap<String, Value>>, Error> {
    let mut pending = collect_pending_manifests(roots);
    let (p_rounds, p_mids): (Vec<String>, Vec<String>) = pending.paged.keys().cloned().unzip();
    let empty = BTreeSet::new();
    let mut stream =
        sqlx::query_as::<_, ManifestPageRow>(include_str!("sql/examples_manifest_pages.sql"))
            .bind(project)
            .bind(&p_rounds)
            .bind(&p_mids)
            .fetch(&mut *db);
    while let Some(page) = stream.try_next().await? {
        let key = (page.round_id, page.manifest_id);
        if let Some(check) = pending.paged.get_mut(&key) {
            let wanted = pending.wanted.get(&key).unwrap_or(&empty);
            check.feed_page(page.ordinal, &page.body, wanted);
        }
    }
    drop(stream);
    Ok(finalize_manifests(pending))
}

fn collect_pending_manifests(roots: &[RootCandidate]) -> PendingManifests {
    let mut pending = PendingManifests {
        wanted: HashMap::new(),
        inline: HashMap::new(),
        paged: HashMap::new(),
    };
    for root in roots {
        let Some(item_id) = root.item_body["id"].as_str() else {
            continue;
        };
        for manifest in [&root.dec_manifest, &root.cur_manifest]
            .into_iter()
            .flatten()
        {
            register_manifest(&mut pending, item_id, manifest);
        }
    }
    pending
}

fn register_manifest(pending: &mut PendingManifests, item_id: &str, manifest: &Value) {
    let (Some(rid), Some(mid)) = (manifest["round_id"].as_str(), manifest["id"].as_str()) else {
        return;
    };
    let key = (rid.to_owned(), mid.to_owned());
    pending
        .wanted
        .entry(key.clone())
        .or_default()
        .insert(item_id.to_owned());
    if manifest.get("items").is_some() {
        if !pending.inline.contains_key(&key)
            && let Some(check) = ManifestCheck::start(manifest)
        {
            pending.inline.insert(key, (check, manifest.clone()));
        }
    } else if !pending.paged.contains_key(&key)
        && let Some(check) = ManifestCheck::start(manifest)
    {
        pending.paged.insert(key, check);
    }
}

fn finalize_manifests(pending: PendingManifests) -> HashMap<ManifestKey, HashMap<String, Value>> {
    let empty = BTreeSet::new();
    let mut verified = HashMap::new();
    for (key, (mut check, body)) in pending.inline {
        check.verify_inline(&body, pending.wanted.get(&key).unwrap_or(&empty));
        if let Some(members) = check.finish() {
            verified.insert(key, members);
        }
    }
    for (key, check) in pending.paged {
        if let Some(members) = check.finish() {
            verified.insert(key, members);
        }
    }
    verified
}

pub(crate) async fn load_candidates_and_current(
    db: &mut PgConnection,
    project: &str,
    items: &[(&RootCandidate, Value)],
) -> Result<(HashMap<String, Value>, HashMap<String, Value>), Error> {
    let mut cand_ids = BTreeSet::new();
    let mut cur_tids = BTreeSet::new();
    for (root, cur_mem) in items {
        for cid in root.target_body["candidate_ids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            cand_ids.insert(cid.to_owned());
        }
        if let Some(tid) = cur_mem["target_id"].as_str() {
            cur_tids.insert(tid.to_owned());
        }
    }
    let c_vec: Vec<String> = cand_ids.into_iter().collect();
    let t_vec: Vec<String> = cur_tids.into_iter().collect();
    let rows: Vec<KindBodyRow> =
        sqlx::query_as(include_str!("sql/examples_candidates_current.sql"))
            .bind(project)
            .bind(&c_vec)
            .bind(&t_vec)
            .fetch_all(&mut *db)
            .await?;
    let mut cands = HashMap::new();
    let mut targets = HashMap::new();
    for row in rows {
        if row.kind == "candidate" {
            cands.insert(row.id, row.body);
        } else {
            targets.insert(row.id, row.body);
        }
    }
    Ok((cands, targets))
}

pub(crate) fn collect_target_candidates<'a>(
    root: &RootCandidate,
    candidates_map: &'a HashMap<String, Value>,
) -> Option<Vec<&'a Value>> {
    let item_id = root.item_body["id"].as_str()?;
    let source_id = root.source_body["id"].as_str()?;
    if root.target_body["item_id"] != item_id || root.target_body["round_id"] != source_id {
        return None;
    }
    let ids = root.target_body["candidate_ids"].as_array()?;
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        out.push(candidates_map.get(id.as_str()?)?);
    }
    Some(out)
}

pub(crate) async fn load_predecessors(
    db: &mut PgConnection,
    project: &str,
    items: &[(&RootCandidate, Vec<&Value>, &Value)],
) -> Result<(HashMap<String, Value>, HashMap<String, Value>), Error> {
    let mut seen = BTreeSet::new();
    for (root, cands, _) in items {
        if !remaining_borrowed(&root.item_body, cands.clone()).is_empty()
            && let (Some(pi), Some(pt)) = (
                root.item_body["predecessor_item_id"].as_str(),
                root.item_body["predecessor_target_id"].as_str(),
            )
        {
            seen.insert((pi.to_owned(), pt.to_owned()));
        }
    }
    let (seed_items, seed_targets): (Vec<String>, Vec<String>) = seen.into_iter().unzip();
    fetch_predecessors(db, project, &seed_items, &seed_targets).await
}

pub(crate) async fn fetch_predecessors(
    db: &mut PgConnection,
    project: &str,
    seed_items: &[String],
    seed_targets: &[String],
) -> Result<(HashMap<String, Value>, HashMap<String, Value>), Error> {
    let rows: Vec<KindBodyRow> = sqlx::query_as(include_str!("sql/examples_predecessors.sql"))
        .bind(project)
        .bind(seed_items)
        .bind(seed_targets)
        .fetch_all(&mut *db)
        .await?;
    let (mut p_items, mut p_targets) = (HashMap::new(), HashMap::new());
    for row in rows {
        if row.kind == "item" {
            p_items.insert(row.id, row.body);
        } else {
            p_targets.insert(row.id, row.body);
        }
    }
    Ok((p_items, p_targets))
}
