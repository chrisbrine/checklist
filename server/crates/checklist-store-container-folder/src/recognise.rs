//! Which stored bindings belong to the folder that the host observes now (CL-1027).
//!
//! A binding with a key fits when the key and the path are the same. A binding from before
//! the keys fits by its name, which holds the Docker ID, or by proof: its fingerprint shows
//! the same path, device and inode, and the present folder is older than the binding's first
//! conversation, so it is the folder of that time. Nothing else fits, and bindings of
//! several projects are refused instead of ordered.

use super::grant::FolderGrant;
use checklist_container_folder::{ContainerFolder, FolderPeer, FolderState};
use checklist_domain::identity::Digest;
use checklist_store_core::Error;
use sqlx::PgConnection;
use std::collections::BTreeSet;

pub(super) struct Observed<'a> {
    pub(super) folder: &'a ContainerFolder,
    pub(super) name: String,
    pub(super) fingerprint: Digest,
    pub(super) key: Option<String>,
    born: Option<i64>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Fit {
    /// The key, or the name that holds the live Docker ID.
    Exact,
    /// The same folder by key or name, but at another path than the binding's.
    Moved,
    /// A binding without a key from an earlier container.
    Proven,
}

impl Fit {
    fn at(same_place: bool) -> Self {
        if same_place { Self::Exact } else { Self::Moved }
    }
}

impl<'a> Observed<'a> {
    pub(super) fn new(folder: &'a ContainerFolder) -> Result<Self, Error> {
        let name = folder.root_ref()?;
        let marks = folder.lasting.as_ref().and_then(|l| l.marks.as_ref());
        let born = marks.map(|marks| marks.born_micros().ok_or(Error::InvalidInput));
        Ok(Self {
            fingerprint: folder.fingerprint(&name)?,
            key: folder.key()?,
            born: born.transpose()?,
            folder,
            name,
        })
    }

    fn fit(&self, row: &FolderGrant) -> Result<Option<Fit>, Error> {
        if let (Some(key), Some(stored)) = (&self.key, &row.folder_key) {
            return Ok((key == stored).then_some(Fit::at(self.same_path(row))));
        }
        if row.root_ref == self.name {
            let same_place = row.fingerprint == self.fingerprint.as_bytes();
            return Ok((!self.newer(row)).then_some(Fit::at(same_place)));
        }
        Ok((self.older(row) && self.same_inode(row)?).then_some(Fit::Proven))
    }

    /// A revoked binding blocks unless the present folder is certainly another one. Without a
    /// key on both sides, the same path or the same inode is enough to block.
    fn blocked_by(&self, row: &FolderGrant) -> Result<bool, Error> {
        if !row.revoked {
            return Ok(false);
        }
        if self.fit(row)?.is_some() {
            return Ok(true);
        }
        let unclear = self.key.is_none() || row.folder_key.is_none();
        Ok(unclear && !self.newer(row) && (self.same_path(row) || self.same_inode(row)?))
    }

    fn same_path(&self, row: &FolderGrant) -> bool {
        row.folder_path.as_ref() == Some(&self.folder.path)
    }

    /// The stored fingerprint is a digest of the name, the path, the device and the inode.
    fn same_inode(&self, row: &FolderGrant) -> Result<bool, Error> {
        Ok(self.folder.fingerprint(&row.root_ref)?.as_bytes() == row.fingerprint)
    }

    fn older(&self, row: &FolderGrant) -> bool {
        matches!((self.born, row.first_session), (Some(born), Some(first)) if born < first)
    }

    fn newer(&self, row: &FolderGrant) -> bool {
        matches!((self.born, row.first_session), (Some(born), Some(first)) if born >= first)
    }
}

/// The stored bindings that concern the observed folder.
pub(super) struct Found<'a> {
    pub(super) observed: Observed<'a>,
    revoked: bool,
    fitting: Vec<(FolderGrant, Fit)>,
    others: Vec<FolderGrant>,
}

impl<'a> Found<'a> {
    pub(super) async fn load(
        db: &mut PgConnection,
        machine: &str,
        peers: &[FolderPeer],
        observed: Observed<'a>,
    ) -> Result<Self, Error> {
        let mut machines = vec![machine];
        machines.extend(peers.iter().map(|peer| peer.issuer.as_str()));
        let rows: Vec<FolderGrant> = sqlx::query_as(include_str!("find.sql"))
            .bind(&observed.name)
            .bind(&observed.key)
            .bind(&machines)
            .fetch_all(db)
            .await?;
        let mut found = Self {
            observed,
            revoked: false,
            fitting: Vec::new(),
            others: Vec::new(),
        };
        for row in rows {
            found.add(row)?;
        }
        Ok(found)
    }

    fn add(&mut self, row: FolderGrant) -> Result<(), Error> {
        self.revoked |= self.observed.blocked_by(&row)?;
        if row.revoked {
            return Ok(());
        }
        match self.observed.fit(&row)? {
            Some(fit) => self.fitting.push((row, fit)),
            None => self.others.push(row),
        }
        Ok(())
    }

    /// The one project that the folder is bound to, or why there is none.
    pub(super) fn project(&self) -> Result<&str, FolderState> {
        if self.revoked {
            return Err(FolderState::Revoked);
        }
        let named = || self.fitting.iter().filter(|(_, fit)| *fit != Fit::Proven);
        let rows: Vec<_> = if named().next().is_some() {
            named().collect()
        } else {
            self.fitting.iter().collect()
        };
        let projects: BTreeSet<_> = rows.iter().map(|(row, _)| &row.project_id).collect();
        if projects.len() > 1 {
            return Err(FolderState::Ambiguous);
        }
        let mut here = rows.iter().filter(|(_, fit)| *fit != Fit::Moved).peekable();
        if here.peek().is_none() {
            return Err(self.unknown(!rows.is_empty()));
        }
        here.find(|(row, _)| row.live)
            .map(|(row, _)| row.project_id.as_str())
            .ok_or(FolderState::ProjectClosed)
    }

    fn unknown(&self, moved: bool) -> FolderState {
        if moved || self.others.iter().any(|row| self.observed.same_path(row)) {
            FolderState::NotRecognised
        } else {
            FolderState::NotBound
        }
    }

    /// True when a bind to `project` would take the folder from the owner's revocation, from
    /// another project, or from a project that is closed to this agent.
    pub(super) fn refuses_bind(&self, project: &str) -> bool {
        self.revoked
            || self
                .fitting
                .iter()
                .any(|(row, fit)| *fit != Fit::Proven && (row.project_id != project || !row.live))
    }

    /// The usable bindings of this folder at this path for `project`.
    pub(super) fn usable(&self, project: &str) -> impl Iterator<Item = &FolderGrant> {
        self.fitting
            .iter()
            .filter(|(_, fit)| *fit != Fit::Moved)
            .map(|(row, _)| row)
            .filter(move |row| row.live && row.project_id == project)
    }

    /// The issuer's binding of `project` that a new bind moves to this folder instead of
    /// adding a row: the folder moved here, or it replaces the one that was at this path.
    pub(super) fn movable(&self, machine: &str, project: &str) -> Option<&FolderGrant> {
        self.observed.key.as_ref()?;
        let own =
            |row: &&FolderGrant| row.machine_id == machine && row.project_id == project && row.live;
        let moved = self.fitting.iter().map(|(row, _)| row).find(own);
        moved.or_else(|| {
            let mut others = self.others.iter().filter(own);
            others.find(|row| self.observed.same_path(row))
        })
    }

    /// A row of this issuer already has the name that a new row would get. The folder then
    /// reuses the inode of another bound folder in the same container.
    pub(super) fn name_taken(&self, machine: &str) -> bool {
        let rows = self.fitting.iter().map(|(row, _)| row).chain(&self.others);
        rows.into_iter()
            .any(|row| row.machine_id == machine && row.root_ref == self.observed.name)
    }
}
