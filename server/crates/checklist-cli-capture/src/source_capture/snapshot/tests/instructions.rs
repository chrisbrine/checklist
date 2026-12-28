use super::*;
use std::collections::BTreeSet;

const SCOPE: &str = "src/lib.rs";

fn scoped_refs(workspace: &BoundWorkspace) -> BTreeMap<String, Value> {
    let extra = [SCOPE.to_owned()];
    let captured = capture(
        workspace,
        CaptureSelection {
            include_paths: &[],
            additional_paths: &extra,
        },
        io::sink(),
        || Ok(()),
        Git::select,
    )
    .unwrap();
    captured
        .instruction_refs
        .into_iter()
        .map(|item| {
            (
                item["path"].as_str().unwrap().to_owned(),
                item["sha256"].clone(),
            )
        })
        .collect()
}

fn changed(before: &BTreeMap<String, Value>, after: &BTreeMap<String, Value>) -> Vec<String> {
    let paths: BTreeSet<_> = before.keys().chain(after.keys()).collect();
    paths
        .into_iter()
        .filter(|path| before.get(*path) != after.get(*path))
        .cloned()
        .collect()
}

#[test]
fn agent_rule_file_edit_changes_scoped_instructions_like_an_agents_md_edit() {
    let fixture = Fixture::new();
    fixture.git(&["init", "-q"]);
    let agents = b"Rules: [work](docs/agents/rules.md). Guide: [guide](docs/guide.md).\n";
    fixture.put("AGENTS.md", agents);
    fixture.put("docs/agents/rules.md", b"Claim before you work.\n");
    fixture.put("docs/guide.md", b"An ordinary linked document.\n");
    fixture.put(SCOPE, b"pub fn scoped() {}\n");
    fixture.git(&["add", "."]);
    fixture.git(&["commit", "-qm", "synthetic"]);
    let workspace = BoundWorkspace::from_observed_root(&fixture.repo, &fixture.binding()).unwrap();
    let base = scoped_refs(&workspace);
    assert_eq!(
        base.keys().collect::<Vec<_>>(),
        ["AGENTS.md", "docs/agents/rules.md"]
    );
    assert_eq!(
        base["docs/agents/rules.md"],
        sha(b"Claim before you work.\n")
    );

    fixture.put("AGENTS.md", b"Rules changed in AGENTS.md itself.\n");
    assert_eq!(changed(&base, &scoped_refs(&workspace)), ["AGENTS.md"]);
    fixture.put("AGENTS.md", agents);
    assert!(changed(&base, &scoped_refs(&workspace)).is_empty());

    fixture.put("docs/agents/rules.md", b"Claim, then review.\n");
    assert_eq!(
        changed(&base, &scoped_refs(&workspace)),
        ["docs/agents/rules.md"]
    );
    fixture.put("docs/agents/rules.md", b"Claim before you work.\n");

    // A linked file outside docs/agents and a new agent rule file.
    fixture.put("docs/guide.md", b"Edited ordinary document.\n");
    assert!(changed(&base, &scoped_refs(&workspace)).is_empty());
    fixture.put("docs/agents/new-rules.md", b"A new rule file.\n");
    assert_eq!(
        changed(&base, &scoped_refs(&workspace)),
        ["docs/agents/new-rules.md"]
    );
}
