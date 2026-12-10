use super::tests::issues;

#[test]
fn qualified_wasm_binding_exports_a_production_entry_point() {
    let findings = issues(&[(
        "wire.rs",
        r#"
        #[wasm_bindgen::prelude::wasm_bindgen(js_name = decode)]
        pub fn decode_response() {}
        #[another_macro::wasm_bindgen]
        pub fn unrelated() {}
    "#,
        false,
    )]);
    assert_eq!(
        findings,
        [("rust-unused-public".into(), "wire.rs::unrelated".into())]
    );
}
