use super::{Admission, Fault, Record, canonical, media, record, rule, stored};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use checklist_domain::media_authoring::sha256;
use media::{
    canonical::ManifestDigest,
    manifest::{PAGE_FAMILY, PAGE_MEMBERS},
};
use serde_json::{Value, json};
use sqlx::PgConnection;

// Keep existing full documents for ordinary rounds. Larger publications use
// the same canonical digest, with immutable membership in bounded records.
const INLINE_MEMBERS: u64 = 4096;

pub(super) struct Member {
    item: Value,
    references: [Value; 2],
}

impl Member {
    pub(super) fn new(item: &Record, target: &Record) -> Result<Self, Fault> {
        Ok(Self {
            item: json!({"item_id":item.id(),"target_id":target.id(),"target_revision":target.revision(),
                "review_basis_signature":stored(&target.body["review_basis_signature"])?}),
            references: [item.reference(), target.reference()],
        })
    }
}

pub(super) struct Manifest {
    root: Record,
    head: ManifestBasis,
    count: u64,
    pages: u64,
    hash: Option<ManifestDigest>,
    items: Vec<Value>,
    references: Vec<Value>,
    previous: Option<Value>,
}

struct ManifestBasis {
    round: String,
    definition: String,
    context: String,
}

impl ManifestBasis {
    fn body(&self) -> Value {
        json!({"round_id":self.round,"type_revision_id":self.definition,"context_id":self.context})
    }

    fn digest(&self, count: u64) -> ManifestDigest {
        ManifestDigest::new(&self.round, &self.definition, &self.context, count)
    }
}

impl Manifest {
    pub(super) fn id(&self) -> &str {
        self.root.id()
    }

    pub(super) fn new(
        round: &Record,
        definition: &Record,
        context: &Record,
        count: u64,
        auth: &Admission,
    ) -> Self {
        let head = ManifestBasis {
            round: round.id().into(),
            definition: definition.id().into(),
            context: context.id().into(),
        };
        let root = record(
            media::MANIFEST,
            round.project(),
            head.body(),
            vec![
                round.reference(),
                definition.reference(),
                context.reference(),
            ],
            auth,
        );
        let previous = round.body["manifest_id"]
            .as_str()
            .map(|id| json!({"type":media::MANIFEST,"id":id,"revision":1}));
        Self {
            root,
            hash: (count > INLINE_MEMBERS).then(|| head.digest(count)),
            head,
            count,
            pages: 0,
            items: Vec::new(),
            references: Vec::new(),
            previous,
        }
    }

    pub(super) async fn push(
        &mut self,
        db: &mut PgConnection,
        member: Member,
        auth: &Admission,
    ) -> Result<(), Fault> {
        if let Some(hash) = &mut self.hash {
            hash.push(&member.item);
        }
        self.items.push(member.item);
        self.references.extend(member.references);
        if self.hash.is_some() && self.items.len() == PAGE_MEMBERS {
            self.save_page(db, auth).await?;
        }
        Ok(())
    }

    async fn save_page(&mut self, db: &mut PgConnection, auth: &Admission) -> Result<(), Fault> {
        let page = record(
            PAGE_FAMILY,
            self.root.project(),
            json!({"round_id":self.head.round,"manifest_id":self.root.id(),
                "ordinal":self.pages,"items":std::mem::take(&mut self.items)}),
            std::mem::take(&mut self.references),
            auth,
        );
        media::insert_record(db, &page, auth.proof).await?;
        self.pages += 1;
        Ok(())
    }

    pub(super) async fn finish(
        mut self,
        db: &mut PgConnection,
        auth: &Admission,
    ) -> Result<Record, Fault> {
        if let Some(hash) = self.hash.take() {
            self.finish_paged_body(db, auth, hash).await?;
        } else {
            let mut basis = self.head.body();
            basis["items"] = json!(self.items);
            let bytes = canonical(&basis);
            self.root.body["items"] = basis["items"].take();
            self.root.body["digest"] = json!(sha256(&bytes));
            self.root.body["canonical_basis_base64"] = json!(STANDARD.encode(bytes));
        }
        let references = self.root.body["record_references"]
            .as_array_mut()
            .ok_or_else(|| rule("CANONICAL_RECORD_INVALID"))?;
        references.append(&mut self.references);
        references.extend(self.previous);
        media::insert_record(db, &self.root, auth.proof).await?;
        Ok(self.root)
    }

    async fn finish_paged_body(
        &mut self,
        db: &mut PgConnection,
        auth: &Admission,
        hash: ManifestDigest,
    ) -> Result<(), Fault> {
        if !self.items.is_empty() {
            self.save_page(db, auth).await?;
        }
        self.root.body["digest"] = json!(hash.finish());
        self.root.body["item_count"] = json!(self.count);
        self.root.body["page_count"] = json!(self.pages);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paged_digest_matches_existing_inline_basis() {
        let head = ManifestBasis {
            round: "round".into(),
            context: "context".into(),
            definition: "definition".into(),
        };
        let items = json!([
            {"item_id":"a","target_id":"a2","target_revision":1,"review_basis_signature":"one"},
            {"item_id":"b","target_id":"b2","target_revision":1,"review_basis_signature":"two"},
        ]);
        let mut hash = head.digest(2);
        for member in items.as_array().unwrap() {
            hash.push(member);
        }
        let mut basis = head.body();
        basis["items"] = items;
        assert_eq!(hash.finish(), sha256(&canonical(&basis)));
    }
}
