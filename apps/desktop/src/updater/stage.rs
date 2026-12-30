use super::{
    archive,
    feed::{Feed, SOURCES},
    manifest::{Manifest, Release},
    native,
    storage::{Ledger, Store, Transaction},
};
use crate::platform::private::Directory;
use anyhow::{Result, bail, ensure};
use checklist_desktop_core::UpdateStream;
use std::{fs, path::PathBuf};
use uuid::Uuid;

#[derive(Clone)]
pub struct Installation {
    pub store: Store,
    pub bundle: PathBuf,
    pub pin: String,
    pub origin: String,
}

pub enum Outcome {
    Current,
    Available(Release),
    Staged(Box<Transaction>),
}

impl Installation {
    pub async fn fetch(&self, stream: UpdateStream, wanted: Option<&Release>) -> Result<Outcome> {
        let ledger = self.store.ledger()?;
        ensure!(ledger.pending.is_none(), "restart already pending");
        for source in SOURCES {
            if let Ok(feed) = Feed::new(source)
                && let Ok(result) = self.select(&feed, &ledger, stream, wanted).await
            {
                return Ok(result);
            }
        }
        // Do not expose errors containing signed URLs, credentials or local paths through IPC.
        bail!("no compatible verified release")
    }

    pub async fn select(
        &self,
        feed: &Feed<'_>,
        ledger: &Ledger,
        stream: UpdateStream,
        wanted: Option<&Release>,
    ) -> Result<Outcome> {
        let policy = self.store.policy()?;
        ensure!(policy.origin == self.origin, "server origin changed");
        let (doc, release) = feed.check(stream, &self.store.pins()?).await?;
        if !ledger.accept(&release)? {
            ensure!(wanted.is_none(), "release changed");
            return Ok(Outcome::Current);
        }
        doc.compatible(&policy.server_schema)?;
        let Some(expected) = wanted else {
            return Ok(Outcome::Available(release));
        };
        ensure!(expected == &release, "release changed after check");
        self.stage(feed, doc, release, native::installed()?).await
    }

    pub(super) async fn stage(
        &self,
        feed: &Feed<'_>,
        doc: Manifest,
        release: Release,
        installed: PathBuf,
    ) -> Result<Outcome> {
        let mut tx = Transaction {
            id: Uuid::new_v4(),
            installed,
            original: String::new(),
            #[cfg(target_os = "macos")]
            original_inode: 0,
            #[cfg(target_os = "macos")]
            targets: None,
            candidate: String::new(),
            release,
            web: None,
            bundle: self.bundle.clone(),
            pin: self.pin.clone(),
            valid_until: doc.valid_until()?,
        };
        tx.original = native::verify(&tx.installed)?;
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::fs::MetadataExt;
            tx.original_inode = fs::metadata(&tx.installed)?.ino();
        }
        ensure!(!tx.work().try_exists()?, "staging conflict");
        #[cfg(target_os = "macos")]
        {
            tx.targets = Some(super::mac::Targets::create(&tx)?);
        }
        self.store.track(&tx)?;
        let result = self.prepare(&mut tx, feed, &doc).await;
        if let Err(error) = result {
            self.discard(&tx)?;
            return Err(error);
        }
        Ok(Outcome::Staged(Box::new(tx)))
    }

    async fn prepare(&self, tx: &mut Transaction, feed: &Feed<'_>, doc: &Manifest) -> Result<()> {
        let _work = Directory::open(tx.work())?;
        let desktop = doc.artifact("desktop", archive::target()?)?;
        let file = tx.work().join("desktop.bin");
        feed.download(&doc.tag(), desktop, &file).await?;
        #[cfg(not(target_os = "macos"))]
        {
            let web = doc.artifact("web-bundle", "any")?;
            let file = tx.work().join("web.tar.gz");
            feed.download(&doc.tag(), web, &file).await?;
            let dest = self.store.web(tx.id);
            let _dir = Directory::open(dest.clone())?;
            let pin = archive::web(&file, &dest)?;
            tx.web = Some(super::storage::Web { id: tx.id, pin });
        }
        archive::desktop(&file, &tx.staged())?;
        tx.candidate = native::verify(&tx.staged())?;
        #[cfg(target_os = "macos")]
        super::mac::distribution(&tx.staged())?;
        Self::copy_helper(tx)
    }

    fn copy_helper(tx: &Transaction) -> Result<()> {
        let original = archive::program(&tx.installed);
        fs::copy(original, tx.helper())?;
        ensure!(
            native::digest(&tx.helper())? == tx.original,
            "helper copy mismatch"
        );
        Ok(())
    }

    pub fn discard(&self, tx: &Transaction) -> Result<()> {
        #[cfg(not(target_os = "macos"))]
        native::retire(&self.store.web(tx.id))?;
        native::retire_work(&tx.retirement(false))?;
        self.store.untrack(tx)
    }
}
