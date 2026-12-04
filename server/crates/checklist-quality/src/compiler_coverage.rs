use std::collections::BTreeSet;

pub(crate) const UNLABELLED: &str = "*";
const PHASE_A: &str = "aarch64-apple-darwin:default";

#[derive(Default)]
pub(crate) struct Coverage {
    measured: BTreeSet<String>,
}

impl Coverage {
    pub(crate) fn add(&mut self, configuration: &str) {
        self.measured.insert(configuration.into());
    }

    pub(crate) fn covers(&self, configurations: &BTreeSet<String>) -> bool {
        self.measured.contains(UNLABELLED)
            || if configurations.is_empty() {
                self.measured.contains(PHASE_A)
            } else {
                configurations.is_subset(&self.measured)
            }
    }
}

pub(crate) fn matches_measurement(
    recorded: &BTreeSet<String>,
    measured: &BTreeSet<String>,
) -> bool {
    // An unlabelled replay declares complete coverage. Legacy caps with no labels
    // came from the default Apple Silicon profile.
    measured.is_empty()
        || if recorded.is_empty() {
            measured.len() == 1 && measured.contains(PHASE_A)
        } else {
            measured.is_subset(recorded)
        }
}

pub(crate) fn valid_label(label: &str) -> bool {
    let Some((triple, feature)) = label.split_once(':') else {
        return false;
    };
    matches!(feature, "default" | "assembled-3i")
        && triple.contains('-')
        && triple
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(crate) fn configuration(target: Option<&str>, assembled: bool) -> String {
    let feature = if assembled { "assembled-3i" } else { "default" };
    let triple = target.map_or_else(host_triple, str::to_owned);
    format!("{triple}:{feature}")
}

fn host_triple() -> String {
    let arch = std::env::consts::ARCH;
    match std::env::consts::OS {
        "macos" => format!("{arch}-apple-darwin"),
        "linux" if cfg!(target_env = "musl") => format!("{arch}-unknown-linux-musl"),
        "linux" => format!("{arch}-unknown-linux-gnu"),
        os => format!("{arch}-{os}"),
    }
}

#[cfg(test)]
mod tests {
    use super::{Coverage, PHASE_A, UNLABELLED};
    use std::collections::BTreeSet;

    #[test]
    fn only_observed_configurations_can_make_entries_stale() {
        let linux = "x86_64-unknown-linux-gnu:assembled-3i";
        let mac_and_linux = BTreeSet::from([PHASE_A.into(), linux.into()]);
        let mut coverage = Coverage::default();
        coverage.add(linux);
        assert!(coverage.covers(&BTreeSet::from([linux.into()])));
        assert!(!coverage.covers(&BTreeSet::new()));
        assert!(!coverage.covers(&mac_and_linux));
        coverage.add(PHASE_A);
        assert!(coverage.covers(&BTreeSet::new()));
        assert!(coverage.covers(&mac_and_linux));
    }

    #[test]
    fn unlabelled_stream_declares_complete_coverage() {
        let mut coverage = Coverage::default();
        coverage.add(UNLABELLED);
        assert!(coverage.covers(&BTreeSet::new()));
        assert!(coverage.covers(&BTreeSet::from(["configuration".into()])));
    }
}
