use super::{Fault, Record, media, rule, string};
use base64::{Engine, engine::general_purpose::STANDARD};
use checklist_domain::media_authoring::{canonical::manifest_basis, sha256};
use media::canonical::canonical;
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// Build the canonical immutable manifest body from exact, scoped members.
/// Publication admits the selected target set and advances the round separately.
pub fn build_manifest(
    round: &Record,
    definition: &Record,
    context: &Record,
    targets: &[(&Record, &Record)],
) -> Result<Value, Fault> {
    let fits = [
        definition.family == media::DEFINITION,
        context.family == media::CONTEXT,
        definition.project() == round.project(),
        context.project() == round.project(),
        context.body["round_id"] == round.id(),
        context.body["type_revision_id"] == definition.id(),
    ];
    if fits.contains(&false) {
        return Err(rule("MEDIA_CONTEXT_CHANGED"));
    }
    let mut members = Vec::new();
    let mut unique = BTreeSet::new();
    for (item, target) in targets {
        let fits = [
            item.family == media::ITEM,
            target.family == media::TARGET,
            item.project() == round.project(),
            target.project() == round.project(),
            item.body["round_id"] == round.id(),
            target.body["item_id"] == item.id(),
            target.body["type_revision_id"] == definition.id(),
            target.body["context_id"] == context.id(),
            target.body["publication_ready"] == true,
            unique.insert(item.id()),
        ];
        if fits.contains(&false) {
            return Err(rule("MEDIA_MANIFEST_CHANGED"));
        }
        members.push(
            json!({"item_id":item.id(),"target_id":target.id(),"target_revision":target.revision(),
            "review_basis_signature":string(&target.body["review_basis_signature"])?}),
        );
    }
    let mut basis = manifest_basis(round.id(), definition.id(), context.id(), members);
    let bytes = canonical(&basis);
    basis["digest"] = json!(sha256(&bytes));
    basis["canonical_basis_base64"] = json!(STANDARD.encode(bytes));
    let mut references = vec![
        round.reference(),
        definition.reference(),
        context.reference(),
    ];
    for (item, target) in targets {
        references.extend([item.reference(), target.reference()]);
    }
    if let Some(id) = round.body["manifest_id"].as_str() {
        references.push(json!({"type":media::MANIFEST,"id":id,"revision":1}));
    }
    basis["record_references"] = json!(references);
    Ok(basis)
}
