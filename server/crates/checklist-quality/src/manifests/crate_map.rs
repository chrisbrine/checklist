use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde::Deserialize;

use crate::{Result, toml_fragments};

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CrateMap {
    crates: BTreeMap<String, Owner>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct Owner {
    area: String,
    #[serde(default)]
    dependencies: BTreeSet<String>,
    #[serde(default)]
    dev_dependencies: BTreeSet<String>,
}

impl CrateMap {
    pub(super) fn load(root: &Path) -> Result<Self> {
        let markdown = fs::read_to_string(root.join("docs/server/architecture.md"))?;
        let mut map = Self::from_markdown(&markdown)?;
        for fragment in toml_fragments::<Self>(&root.join("quality/crates.d"))? {
            map.merge(fragment)?;
        }
        map.validate()?;
        Ok(map)
    }

    pub(super) fn owns(&self, owner: &str) -> bool {
        self.crates.contains_key(owner)
    }

    pub(super) fn permits(&self, owner: &str, peer: &str, kind: Option<&str>) -> bool {
        self.crates.get(owner).is_some_and(|owner| {
            owner.dependencies.contains(peer)
                || kind == Some("dev") && owner.dev_dependencies.contains(peer)
        })
    }

    fn from_markdown(markdown: &str) -> Result<Self> {
        let (_, rest) = markdown
            .split_once("<!-- quality-crate-map -->")
            .ok_or("crate map opening marker missing")?;
        let (table, rest) = rest
            .split_once("<!-- /quality-crate-map -->")
            .ok_or("crate map closing marker missing")?;
        if rest.contains("<!-- quality-crate-map -->") {
            return Err("duplicate crate map".into());
        }
        let mut map = Self::default();
        for row in table.trim().lines().skip(2) {
            let columns = row.trim().trim_matches('|').split('|').map(str::trim);
            let [name, area, dependencies]: [&str; 3] = columns
                .collect::<Vec<_>>()
                .try_into()
                .map_err(|_| format!("invalid crate map row: {row}"))?;
            let (dev, normal): (Vec<_>, Vec<_>) = dependencies
                .split(',')
                .map(str::trim)
                .filter(|peer| !peer.is_empty())
                .partition(|peer| peer.starts_with("dev:"));
            let owner = Owner {
                area: area.into(),
                dependencies: normal.into_iter().map(str::to_owned).collect(),
                dev_dependencies: dev.into_iter().map(|peer| peer[4..].to_owned()).collect(),
            };
            map.add(name.into(), owner)?;
        }
        if map.crates.is_empty() {
            return Err("crate map is empty".into());
        }
        Ok(map)
    }

    fn merge(&mut self, fragment: Self) -> Result<()> {
        for (name, owner) in fragment.crates {
            self.add(name, owner)?;
        }
        Ok(())
    }

    fn add(&mut self, name: String, owner: Owner) -> Result<()> {
        if self.crates.contains_key(&name) {
            return Err(format!("duplicate crate map owner: {name}").into());
        }
        self.crates.insert(name, owner);
        Ok(())
    }

    fn validate(&self) -> Result<()> {
        validate_crate_map(self)
    }
}

fn validate_crate_map(map: &CrateMap) -> Result<()> {
    for (name, owner) in &map.crates {
        if name.is_empty() || owner.area.trim().is_empty() {
            return Err(format!("missing crate name or area: {name}").into());
        }
        let invalid_peer = owner
            .dependencies
            .iter()
            .chain(&owner.dev_dependencies)
            .find(|peer| !map.owns(peer) || *peer == name);
        if let Some(peer) = invalid_peer {
            return Err(format!("invalid crate map dependency: {name} -> {peer}").into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::CrateMap;

    const TABLE: &str = "<!-- quality-crate-map -->\n| Crate | Area | Edges |\n|---|---|---|\n| a | A | |\n<!-- /quality-crate-map -->";
    const FRAGMENT: &str = "[crates.b]\narea = 'B'\ndev-dependencies = ['a']";

    #[test]
    fn fragments_add_owned_crates_and_keep_dev_edges_dev_only() {
        let mut map = CrateMap::from_markdown(TABLE).unwrap();
        map.merge(toml::from_str(FRAGMENT).unwrap()).unwrap();
        map.validate().unwrap();
        assert!(map.permits("b", "a", Some("dev")));
        assert!(!map.permits("b", "a", None));
        assert!(!map.permits("b", "a", Some("build")));
        assert!(!map.permits("a", "b", Some("dev")));
    }

    #[test]
    fn fragments_refuse_duplicate_owners_and_unknown_dependencies() {
        let mut map = CrateMap::from_markdown(TABLE).unwrap();
        map.merge(toml::from_str(FRAGMENT).unwrap()).unwrap();
        assert!(map.merge(toml::from_str(FRAGMENT).unwrap()).is_err());
        let unknown = "[crates.c]\narea = 'C'\ndependencies = ['missing']";
        map.merge(toml::from_str(unknown).unwrap()).unwrap();
        assert!(map.validate().is_err());
    }
}
