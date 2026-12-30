use super::{JOURNAL, Records};
use crate::state::State;
use anyhow::{Context, Result, ensure};
use std::collections::BTreeSet;
use uuid::Uuid;

const MAX_ROWS: usize = 8192;
const MAX_BYTES: usize = 64 * 1024 * 1024 - 28;

// UUIDv4 page IDs have no time ordering. Keep an exact, encrypted replay fence
// independent of the bounded receipt cache. Never store args or tokens in it.
fn shard(id: Uuid) -> String {
    format!("settled-{:02x}", id.as_bytes()[0])
}

pub(super) fn check(state: &State, id: Uuid) -> Result<()> {
    let ids: BTreeSet<Uuid> = state.load(&shard(id))?.unwrap_or_default();
    ensure!(
        !ids.contains(&id),
        "receipt compacted, reconcile before retry"
    );
    Ok(())
}

fn retire(state: &State, id: Uuid) -> Result<()> {
    let name = shard(id);
    let mut ids: BTreeSet<Uuid> = state.load(&name)?.unwrap_or_default();
    if ids.insert(id) {
        state.store(&name, &ids)?;
    }
    Ok(())
}

pub(super) fn save(state: &State, rows: &mut Records, latest: Uuid) -> Result<()> {
    let mut bytes = serde_json::to_vec(rows)?.len();
    while rows.len() > MAX_ROWS || bytes > MAX_BYTES {
        let eligible = |id: &&Uuid| rows[id].receipt.is_some();
        let id = rows
            .keys()
            .filter(eligible)
            .find(|id| **id != latest)
            .or_else(|| rows.keys().find(eligible))
            .copied()
            .context("pending intents exceed journal capacity")?;
        // Persist the fence first. After a crash the old journal still wins and
        // can only replay its original server command ID, never a new admission.
        retire(state, id)?;
        let row = rows.remove(&id).context("missing settled action")?;
        bytes = bytes.saturating_sub(serde_json::to_vec(&row)?.len() + 40);
    }
    state.store(JOURNAL, rows)
}
