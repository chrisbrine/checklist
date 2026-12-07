use super::*;
use serde_json::json;

#[test]
fn sealed_metadata_streams_distinguish_a_singleton_from_a_namespace() {
    const BASE: &str = "command-operation-purge-epoch";
    let current = wire::inventory::stream_path("metadata", "command-operation-purge-epoch:");
    let old = wire::inventory::historical_stream_path("metadata", BASE);
    assert_eq!(
        current,
        "records/metadata--command-operation-purge-epoch~3a.ndjson"
    );
    for (singleton, namespace, accepted) in [
        (Some(old.as_str()), current.as_str(), true),
        (None, old.as_str(), true),
        (Some(old.as_str()), old.as_str(), false),
        (Some(current.as_str()), old.as_str(), false),
    ] {
        let mut families = Vec::new();
        let mut files = BTreeMap::new();
        add_test_streams(&mut families, &mut files, singleton, namespace);
        let inventory = Inventory {
            families: &families,
            files: &files,
            event_head: 0,
            high_water: 0,
        };
        assert_eq!(
            inventory
                .validate::<Error>(std::iter::empty(), false)
                .is_ok(),
            accepted
        );
    }
}

fn add_test_streams(
    families: &mut Vec<Family>,
    files: &mut BTreeMap<String, Blob>,
    singleton: Option<&str>,
    namespace: &str,
) {
    let empty = hex(&digest(b""));
    for (table, label) in wire::inventory::RECORD_FAMILIES
        .split_whitespace()
        .map(|label| ("records", label))
        .chain([
            ("events", "events"),
            ("sqlite_sequence", "events"),
            ("cursors", "excluded"),
        ])
    {
        families.push(
            serde_json::from_value(json!({
                "table":table, "label":label, "path":null, "counts":{}, "sha256":empty,
            }))
            .unwrap(),
        );
    }
    let hash = hex(&digest(b"fixture"));
    let streams = singleton
        .map(|path| ("command-operation-purge-epoch", path))
        .into_iter()
        .chain([("command-operation-purge-epoch:", namespace)]);
    for (label, path) in streams {
        families.push(
            serde_json::from_value(json!({
                "table":"metadata","label":label,"path":path,"counts":{"retained":1},"sha256":hash,
            }))
            .unwrap(),
        );
        files.insert(
            path.into(),
            serde_json::from_value(json!({
                "path":path,"bytes":"7","record_count":1,"sha256":hash,
            }))
            .unwrap(),
        );
    }
}

#[test]
fn sealed_line_reader_accepts_the_limit_and_one_byte_under() {
    use std::io::Cursor;

    let limit = wire::limits::get("sealed_line_bytes");
    let mut line = Vec::new();
    for size in [limit - 1, limit, limit + 1] {
        let mut bytes = vec![b'x'; size];
        bytes[size - 1] = b'\n';
        let result = next(&mut Cursor::new(bytes), &mut line);
        assert_eq!(result.is_ok(), size <= limit);
        assert_eq!(line.len(), size);
    }
}

#[test]
fn every_command_disposition_requires_its_signed_source_ordinal() {
    for disposition in ["retained", "redacted", "tombstoned"] {
        let family: Family = serde_json::from_value(json!({
            "table":"commands", "label":disposition, "counts":{(disposition):1},
            "sha256":"0".repeat(64), "path":null,
        }))
        .unwrap();
        let mut value = json!({
            "key": ["fictional-owner", Uuid::new_v4()],
            "revision": null, "source_ordinal": null, "source_epic_payload": null,
            "disposition": disposition, "body": {"legacy_digest": "0".repeat(64), "result": {}}
        });
        let frame = |line: &Value| [super::super::canonical(line).unwrap(), vec![b'\n']].concat();
        assert!(matches!(
            read_line(&family, &frame(&value)),
            Err(Error::Invalid("legacy command source ordinal"))
        ));
        value["source_ordinal"] = "9007199254740993".into();
        let line = read_line(&family, &frame(&value)).unwrap();
        assert_eq!(line.ordinal().unwrap(), Some(9_007_199_254_740_993));
        assert_eq!(line.storage_order(&family.table).unwrap(), None);
    }
}

#[test]
fn importer_admits_sealed_inventory_and_refuses_every_wire_mutation() {
    let root = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("checklist-sealed-inventory-{}", Uuid::new_v4()));
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../checklist-difftest/fixtures/7Ac/sealed_inventory.py");
    let generated = std::process::Command::new("python3")
        .args([
            "-B",
            script.to_str().unwrap(),
            "cases",
            root.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(generated.status.success(), "{:?}", generated.stderr);
    let cases = std::fs::read_dir(&root)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let hash = digest(&std::fs::read(entry.path().join("manifest.json")).unwrap());
            (entry.file_name(), Bundle::open(&entry.path(), hash).is_ok())
        })
        .collect::<Vec<_>>();
    let valid = root.join("valid");
    let approved = digest(&std::fs::read(valid.join("manifest.json")).unwrap());
    let bundle = Bundle::open(&valid, approved).unwrap();
    let path = valid.join(wire::manifest::MANAGED_PATH);
    let mut replacement = std::fs::read(&path).unwrap();
    let offset = replacement.iter().position(|&byte| byte == b'0').unwrap();
    replacement[offset] = b'9';
    std::fs::write(path, &replacement).unwrap();
    assert!(Bundle::open(&valid, approved).is_err());
    assert_eq!(
        bundle
            .managed()
            .unwrap()
            .collect::<Result<Vec<_>>>()
            .unwrap()
            .len(),
        7
    );
    drop(bundle);
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(cases.len(), 21);
    for (name, accepted) in cases {
        assert_eq!(accepted, name == "valid", "{name:?}");
    }
}
