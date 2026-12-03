use std::path::PathBuf;

use serde::Deserialize;

#[derive(Deserialize)]
#[serde(tag = "reason", rename_all = "kebab-case")]
pub(super) enum Event {
    CompilerMessage {
        package_id: String,
        message: Marker,
    },
    CompilerArtifact(Artifact),
    BuildScriptExecuted {
        package_id: String,
        out_dir: PathBuf,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
pub(super) struct Artifact {
    pub(super) package_id: String,
    pub(super) manifest_path: PathBuf,
    pub(super) target: Target,
    pub(super) filenames: Vec<PathBuf>,
    pub(super) fresh: bool,
}

#[derive(Deserialize)]
pub(super) struct Marker {
    pub(super) checklist_invocation: Option<String>,
    pub(super) checklist_receipt: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct Target {
    pub(super) kind: Vec<String>,
    pub(super) edition: String,
    pub(super) name: String,
    pub(super) src_path: PathBuf,
}

impl Target {
    pub(super) fn is_build_script(&self) -> bool {
        self.kind.iter().any(|kind| kind == "custom-build")
    }
}
