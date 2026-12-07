//! Read sealed rows with the same conversions and argument encoders as projection.

use super::{event_time, metadata, project_event_row, receipts, records, target::Target};
use crate::importer::{
    Digest, Error, Result,
    bundle::{self, Bundle, Family, Line},
};
use checklist_move_json::index::{FrameIndex, Refusals};
use serde::Serialize;
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    fs::File,
    io::{BufReader, Seek, SeekFrom},
    path::Path,
};
use uuid::Uuid;

pub(super) struct Source<'a> {
    pub(super) bundle: &'a Bundle,
    index: FrameIndex<&'a str>,
    commands: RefCell<HashMap<[u8; 16], String>>,
}

impl<'a> Source<'a> {
    fn new(bundle: &'a Bundle) -> Result<Self> {
        let mut source = Self {
            bundle,
            index: FrameIndex::default(),
            commands: RefCell::default(),
        };
        for (family, path) in bundle
            .families
            .iter()
            .filter(|family| matches!(family.table.as_str(), "commands" | "metadata" | "records"))
            .filter_map(|family| family.path.as_deref().map(|path| (family, path)))
        {
            let input = source.open(path)?;
            source
                .index
                .add(path, &family.table, &family.label, input)?;
        }
        Ok(source)
    }

    pub(super) fn find(&self, family: &str, key: &str) -> Result<Option<Line>> {
        self.index
            .location(false, family, key)
            .map(|(path, offset)| self.read(path, offset))
            .transpose()
    }

    pub(super) fn command(&self, principal: &str, id: &str) -> Result<Option<Line>> {
        self.index
            .location(true, principal, id)
            .map(|(path, offset)| self.read(path, offset))
            .transpose()
    }

    pub(super) fn reserve_command(&self, uuid: Uuid, key: &str) -> bool {
        self.commands
            .borrow_mut()
            .entry(*uuid.as_bytes())
            .or_insert_with(|| key.into())
            == key
    }

    fn read(&self, path: &str, offset: u64) -> Result<Line> {
        let mut file = self.open(path)?;
        file.seek(SeekFrom::Start(offset))?;
        let mut raw = Vec::new();
        if !bundle::next(&mut file, &mut raw)? {
            return Err(Error::Conflict("preflight source row disappeared"));
        }
        crate::importer::parse(&raw)
    }

    fn open(&self, path: &str) -> Result<BufReader<File>> {
        Ok(BufReader::new(self.bundle.root.file(path)?))
    }
}

pub(in crate::importer) async fn check(path: &Path, manifest: Digest, build: Digest) -> Result<()> {
    let bundle = Bundle::open(path, manifest)?;
    let report = check_bundle(&bundle).await?;
    println!(
        "{}",
        serde_json::json!({"manifest_sha256": crate::importer::hex(&manifest),
                          "importer_build": crate::importer::hex(&build), "refusals": report})
    );
    Ok(())
}

#[derive(Default, Serialize)]
struct PreflightReport {
    #[serde(flatten)]
    sampled: Refusals,
    by_reason: BTreeMap<String, u64>,
}

impl PreflightReport {
    fn record(&mut self, stream: &str, ordinal: u64, result: Result<()>) {
        if let Err(error) = result {
            let reason = error.to_string();
            *self.by_reason.entry(reason.clone()).or_default() += 1;
            self.sampled.record(stream, ordinal, Some(reason));
        }
    }
}

async fn check_bundle(bundle: &Bundle) -> Result<PreflightReport> {
    let source = Source::new(bundle)?;
    let marks = receipts::Marks::read(&mut Target::Dry(&source, None))
        .await
        .unwrap_or_default();
    let mut state = Check {
        source: &source,
        report: PreflightReport::default(),
        ordinals: HashSet::new(),
        marks,
    };
    for family in &bundle.families {
        state.run(family).await?;
    }
    for (index, entry) in bundle.managed()?.enumerate() {
        let result =
            records::check_reference(&mut Target::Dry(&source, None), &entry?, bundle.captured_at)
                .await;
        state
            .report
            .record("managed inventory", index as u64 + 1, result);
    }
    Ok(state.report)
}

struct Check<'a> {
    source: &'a Source<'a>,
    report: PreflightReport,
    ordinals: HashSet<i64>,
    marks: receipts::Marks,
}

impl Check<'_> {
    async fn run(&mut self, family: &Family) -> Result<()> {
        let Some(path) = &family.path else {
            return Ok(());
        };
        let mut file = self.source.open(path)?;
        let mut raw = Vec::new();
        let mut ordinal = 0;
        while bundle::next(&mut file, &mut raw)? {
            ordinal += 1;
            let result = self.row(family, &raw).await;
            self.report.record(path, ordinal, result);
        }
        Ok(())
    }

    async fn row(&mut self, family: &Family, raw: &[u8]) -> Result<()> {
        let row = bundle::read_line(family, raw)?;
        super::super::stage::check_sealed_row(&row, family, raw)?;
        let mut target = Target::Dry(self.source, None);
        let bundle = self.source.bundle;
        match family.table.as_str() {
            "events" => project_event_row(&mut target, &row, event_time(&row)?).await,
            "records" => records::check_row(&mut target, &family.label, &row).await,
            "commands" => {
                receipts::project_receipt(
                    &mut target,
                    &row,
                    &self.marks,
                    &mut self.ordinals,
                    bundle.incarnation,
                )
                .await
            }
            "metadata" => metadata::check_row(&mut target, &family.label, &row, bundle).await,
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
#[path = "preflight_tests.rs"]
mod tests;
