// Keep the libtest selectors stable while the scenario steps live in smaller modules.
macro_rules! storage_cases {
    ($($module:ident::$name:ident => $reason:literal),+ $(,)?) => {
        $(
            #[tokio::test]
            #[cfg_attr(not(feature = "assembled-3i"), ignore = $reason)]
            async fn $name() {
    if !checklist_test_pg::has_disposable_db(module_path!()) {
        return;
    }
                $module::$name().await;
            }
        )+
    };
}

pub(super) use storage_cases;
