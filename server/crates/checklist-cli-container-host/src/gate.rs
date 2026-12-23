//! Bound connections during admission and while serving.

use std::{
    collections::BTreeMap,
    io,
    sync::{Arc, Mutex},
};

/// A fixed number of connection permits, with a separate limit per key.
pub(crate) struct Gate {
    used: Mutex<BTreeMap<String, usize>>,
    limit: usize,
    per_key: usize,
}

/// One connection permit. Dropping it frees the permit.
pub(crate) struct Permit(Arc<Gate>, String);

impl Gate {
    /// Create a gate with `limit` total permits and at most `per_key` per key.
    pub(crate) fn new(limit: usize, per_key: usize) -> Arc<Self> {
        Arc::new(Self {
            used: Mutex::default(),
            limit,
            per_key,
        })
    }

    /// A permit for `key`, or `None` when all permits or all permits of `key` are in use.
    pub(crate) fn try_acquire(self: &Arc<Self>, key: &str) -> Option<Permit> {
        self.acquire(key).ok().flatten()
    }

    /// As with `try_acquire`, with a separate error if the limit cannot be checked.
    pub(crate) fn acquire(self: &Arc<Self>, key: &str) -> io::Result<Option<Permit>> {
        let mut used = self
            .used
            .lock()
            .map_err(|_| io::Error::other("Checklist connection limits unavailable"))?;
        let total: usize = used.values().sum();
        let own = used.entry(key.to_owned()).or_default();
        if total >= self.limit || *own >= self.per_key {
            return Ok(None);
        }
        *own += 1;
        Ok(Some(Permit(Arc::clone(self), key.to_owned())))
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        let Ok(mut used) = self.0.used.lock() else {
            return;
        };
        let left = used.get(&self.1).map_or(0, |own| own.saturating_sub(1));
        if left == 0 {
            used.remove(&self.1);
        } else {
            used.insert(self.1.clone(), left);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Read, os::unix::net::UnixStream, time::Duration};

    #[test]
    fn a_full_gate_refuses_until_a_permit_returns() {
        let gate = Gate::new(2, 2);
        let first = gate.try_acquire("a").unwrap();
        let _second = gate.try_acquire("b").unwrap();
        assert!(gate.try_acquire("c").is_none());
        drop(first);
        assert!(gate.try_acquire("c").is_some());
    }

    #[test]
    fn one_container_takes_only_its_share() {
        let gate = Gate::new(16, 4);
        let flood: Vec<_> = (0..4).map(|_| gate.try_acquire("a").unwrap()).collect();
        assert!(gate.try_acquire("a").is_none());
        assert!(gate.try_acquire("b").is_some());
        drop(flood);
        assert!(gate.try_acquire("a").is_some());
    }

    #[test]
    fn acquisition_distinguishes_a_full_pool_from_an_unavailable_pool() {
        let gate = Gate::new(1, 1);
        let _permit = gate.acquire("a").unwrap().unwrap();
        assert!(gate.acquire("b").unwrap().is_none());

        let poisoned = Arc::clone(&gate);
        assert!(
            std::thread::spawn(move || {
                let _held = poisoned.used.lock().unwrap();
                panic!("poison the fixture mutex");
            })
            .join()
            .is_err()
        );
        assert!(gate.acquire("b").is_err());
        assert!(gate.try_acquire("b").is_none());
    }

    #[test]
    fn a_silent_connection_times_out_and_frees_its_permit() {
        let gate = Gate::new(1, 1);
        let permit = gate.try_acquire("a").unwrap();
        let (_shim, mut host) = UnixStream::pair().unwrap();
        host.set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let thread = std::thread::spawn(move || {
            let _permit = permit;
            let mut buf = [0_u8; 1];
            host.read(&mut buf).is_err()
        });
        assert!(gate.try_acquire("b").is_none());
        assert!(thread.join().unwrap());
        assert!(gate.try_acquire("b").is_some());
    }
}
