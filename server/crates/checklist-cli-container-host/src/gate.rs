//! Bound the connection threads that are still in admission.
//!
//! The accept loop takes a permit before it starts a thread and refuses at once when
//! none is free. The thread gives the permit back when admission ends. Each container
//! (key: the Docker ID from the peer's cgroup) may hold only a share of the permits, so
//! a connect loop in one container cannot keep the others out.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

/// A fixed number of admission permits, and a smaller number for each key.
pub(crate) struct Gate {
    used: Mutex<BTreeMap<String, usize>>,
    limit: usize,
    per_key: usize,
}

/// One admission permit. Dropping it frees the permit.
pub(crate) struct Permit(Arc<Gate>, String);

impl Gate {
    pub(crate) fn new(limit: usize, per_key: usize) -> Arc<Self> {
        Arc::new(Self {
            used: Mutex::default(),
            limit,
            per_key,
        })
    }

    /// A permit for `key`, or `None` when all permits or all permits of `key` are in use.
    pub(crate) fn try_acquire(self: &Arc<Self>, key: &str) -> Option<Permit> {
        let mut used = self.used.lock().ok()?;
        let total: usize = used.values().sum();
        let own = used.entry(key.to_owned()).or_default();
        if total >= self.limit || *own >= self.per_key {
            return None;
        }
        *own += 1;
        Some(Permit(Arc::clone(self), key.to_owned()))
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
    use crate::passing::receive_stdio;
    use std::{os::unix::net::UnixStream, time::Duration};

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
        assert!(
            gate.try_acquire("a").is_none(),
            "a fifth permit for one container"
        );
        let other = gate.try_acquire("b");
        assert!(other.is_some(), "another container still gets a permit");
        drop(flood);
        assert!(gate.try_acquire("a").is_some());
    }

    #[test]
    fn a_silent_connection_times_out_and_frees_its_permit() {
        let gate = Gate::new(1, 1);
        let permit = gate.try_acquire("a").unwrap();
        let (_shim, host) = UnixStream::pair().unwrap();
        host.set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let thread = std::thread::spawn(move || {
            let _permit = permit;
            receive_stdio(&host).is_err()
        });
        assert!(gate.try_acquire("b").is_none());
        assert!(thread.join().unwrap());
        assert!(gate.try_acquire("b").is_some());
    }
}
