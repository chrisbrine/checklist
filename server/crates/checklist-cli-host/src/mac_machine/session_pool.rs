//! Bounded session-pool eviction for the Mac provider broker (32-session cap).
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(crate) const MAX_SESSIONS: usize = 32;
pub(crate) const IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);

fn evict_if<T>(
    map: &mut BTreeMap<Uuid, T>,
    meta: &[(Uuid, bool, Instant)],
    out: &mut Vec<Uuid>,
    mut pred: impl FnMut(bool, Instant) -> bool,
) {
    for &(id, exp, t) in meta {
        if pred(exp, t) && map.remove(&id).is_some() {
            out.push(id);
        }
    }
}

pub(crate) fn evict_for_capacity<T>(
    map: &mut BTreeMap<Uuid, T>,
    target: Uuid,
    now: Instant,
    mut state: impl FnMut(&mut T) -> Option<(bool, Instant)>,
) -> Result<Vec<Uuid>, ()> {
    if map.contains_key(&target) || map.len() < MAX_SESSIONS {
        return Ok(Vec::new());
    }
    let meta: Vec<_> = map
        .iter_mut()
        .filter_map(|(&id, e)| state(e).map(|(exp, t)| (id, exp, t)))
        .collect();
    let mut out = Vec::new();
    evict_if(map, &meta, &mut out, |exp, _| exp);
    if map.len() >= MAX_SESSIONS {
        let idle = |t| now.saturating_duration_since(t) >= IDLE_TIMEOUT;
        evict_if(map, &meta, &mut out, |_, t| idle(t));
    }
    if map.len() >= MAX_SESSIONS
        && let Some(&(id, _, _)) = meta
            .iter()
            .filter(|x| map.contains_key(&x.0))
            .min_by_key(|x| x.2)
    {
        map.remove(&id);
        out.push(id);
    }
    (map.len() < MAX_SESSIONS).then_some(out).ok_or(())
}
#[cfg(test)]
mod tests {
    use super::*;
    type Entry = (bool, Instant, bool);
    fn state(e: &mut Entry) -> Option<(bool, Instant)> {
        e.2.then_some((e.0, e.1))
    }
    fn fill(n: usize, base: Instant, exp: bool, rel: bool) -> BTreeMap<Uuid, Entry> {
        (0..n)
            .map(|i| {
                let u = Uuid::from_u128(i as u128 + 1);
                (u, (exp, base + Duration::from_secs(i as u64), rel))
            })
            .collect()
    }
    #[test]
    fn evicts_expired_sessions_first_at_cap() {
        let base = Instant::now();
        let mut s = fill(MAX_SESSIONS, base, false, true);
        let exp = Uuid::from_u128(10);
        s.get_mut(&exp).unwrap().0 = true;
        let now = base + Duration::from_secs(60);
        let ev = evict_for_capacity(&mut s, Uuid::from_u128(999), now, state);
        assert_eq!(ev.unwrap(), [exp]);
        assert_eq!(s.len(), MAX_SESSIONS - 1);
    }
    #[test]
    fn evicts_idle_sessions_when_none_expired() {
        let base = Instant::now();
        let mut s = fill(MAX_SESSIONS, base, false, true);
        let now = base + IDLE_TIMEOUT + Duration::from_secs(5);
        for (_, e) in s
            .iter_mut()
            .filter(|&(&id, _)| id != Uuid::from_u128(1) && id != Uuid::from_u128(2))
        {
            e.1 = now - Duration::from_secs(10);
        }
        let ev = evict_for_capacity(&mut s, Uuid::from_u128(999), now, state);
        assert_eq!(ev.unwrap(), [Uuid::from_u128(1), Uuid::from_u128(2)]);
        assert_eq!(s.len(), MAX_SESSIONS - 2);
    }
    #[test]
    fn falls_back_to_oldest_releasable_and_refuses_when_all_pinned() {
        let base = Instant::now();
        let mut s = fill(MAX_SESSIONS, base, false, true);
        s.get_mut(&Uuid::from_u128(1)).unwrap().2 = false;
        let now = base + Duration::from_secs(60);
        let t = Uuid::from_u128(999);
        let ev = evict_for_capacity(&mut s, t, now, state);
        assert_eq!(ev.unwrap(), [Uuid::from_u128(2)]);
        let mut p = fill(MAX_SESSIONS, base, true, false);
        let res = evict_for_capacity(&mut p, t, now + IDLE_TIMEOUT, state);
        assert!(res.is_err());
        assert_eq!(p.len(), MAX_SESSIONS);
    }
}
