type CatalogDifference<'a> = (&'a str, String, Option<&'a Value>, Option<&'a Value>);

fn catalog_differences<'a>(
    tool: &'a str,
    pointer: &str,
    old: Option<&'a Value>,
    new: Option<&'a Value>,
    differences: &mut Vec<CatalogDifference<'a>>,
) {
    if old == new {
        return;
    }
    if let (Some(old), Some(new)) = (
        old.and_then(Value::as_object),
        new.and_then(Value::as_object),
    ) {
        let keys: BTreeSet<_> = old.keys().chain(new.keys()).collect();
        for key in keys {
            let key_pointer = key.replace('~', "~0").replace('/', "~1");
            catalog_differences(
                tool,
                &format!("{pointer}/{key_pointer}"),
                old.get(key),
                new.get(key),
                differences,
            );
        }
    } else {
        differences.push((tool, pointer.to_owned(), old, new));
    }
}

fn assert_catalogs(role: &str, rust: &BTreeMap<String, Value>, baseline: &BTreeMap<String, Value>) {
    assert_eq!(
        rust.keys().collect::<Vec<_>>(),
        baseline.keys().collect::<Vec<_>>(),
        "{role} catalog tool names"
    );
    for (name, tool) in rust {
        assert_eq!(
            tool, &baseline[name],
            "{role}/{name} catalog definition differs"
        );
    }
}
