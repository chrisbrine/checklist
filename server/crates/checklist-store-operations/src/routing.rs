use checklist_domain::{project_transfer, retention_records};

pub const PRIVATE_METHODS: &[&str] = &[
    "backup_create",
    "backup_export",
    "backup_prune_preview",
    "backup_prune",
    "backup_incomplete_preview",
    "backup_incomplete_retire",
    "restore_preview",
    "restore_create",
];

const PROJECT_METHODS: &[&str] = &[
    "status_retire",
    "relation_import",
    "epic_delete",
    "media_type_adopt",
    "media_type_retire",
    "project_settings_save",
    "project_icon_import",
];

const PRODUCTION_METHODS: &[&str] = &[
    "task_purge_preview",
    "task_purge",
    "attachment_cleanup_preview",
    "task_archive",
    "media_intake_preview",
    "media_intake_confirm",
    "media_intake_capture",
    "media_round_publish",
    "media_round_successor",
    "media_round_delete",
];

pub const DELETION: &str = "media_round_delete";

const TRANSFER_METHODS: &[&str] = &[
    "import_preview",
    "import_commit",
    "import_rollback",
    "export_project",
];

pub fn production_method(method: &str) -> Option<&'static str> {
    PRODUCTION_METHODS
        .iter()
        .chain(TRANSFER_METHODS)
        .copied()
        .find(|name| *name == method)
}

pub fn retention_method(method: &str) -> Option<retention_records::Method> {
    use retention_records::Method::*;
    [PurgePreview, Purge, ArchivePreview, ArchiveWithCleanup]
        .into_iter()
        .find(|candidate| candidate.name() == method)
}

pub fn transfer_method(method: &str) -> Option<project_transfer::Method> {
    use project_transfer::Method::*;
    [Preview, Commit, Rollback, Export]
        .into_iter()
        .find(|candidate| candidate.name() == method)
}

pub fn operation_methods(transfer_available: bool) -> Vec<&'static str> {
    let mut methods: Vec<_> = PROJECT_METHODS
        .iter()
        .chain(PRODUCTION_METHODS)
        .copied()
        .filter(|method| *method != DELETION)
        .collect();
    if transfer_available {
        methods.extend(TRANSFER_METHODS);
    }
    methods
}
