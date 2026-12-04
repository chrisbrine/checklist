//! Command-line argument boundary for the private destination operator.

use crate::{required_option, required_path};
use clap::Command as Parser;
use std::{
    ffi::{OsStr, OsString},
    path::PathBuf,
    process::{Command, ExitCode},
};

struct Arguments {
    operator_config: PathBuf,
    bundle: PathBuf,
    manifest_sha256: String,
    capture_manifest: PathBuf,
    source_fence: PathBuf,
    source_fence_sha256: String,
    operation: Operation,
}

enum Operation {
    Stage,
    Project,
    LinkIdentity {
        link_receipt: PathBuf,
        present_authority_signature: PathBuf,
    },
    Promote {
        verification: PathBuf,
        owner_approval: PathBuf,
    },
}

impl Arguments {
    fn try_parse_from(
        args: impl IntoIterator<Item = impl Into<OsString> + Clone>,
    ) -> Result<Self, clap::Error> {
        let mut command = import_command().try_get_matches_from(args)?;
        let (name, mut args) = command
            .remove_subcommand()
            .expect("required import operation");
        let operation = match name.as_str() {
            "stage" => Operation::Stage,
            "project" => Operation::Project,
            "link-identity" => Operation::LinkIdentity {
                link_receipt: args
                    .remove_one("link-receipt")
                    .expect("required link receipt"),
                present_authority_signature: args
                    .remove_one("present-authority-signature")
                    .expect("required current authority signature"),
            },
            "promote" => Operation::Promote {
                verification: args
                    .remove_one("verification")
                    .expect("required verification"),
                owner_approval: args
                    .remove_one("owner-approval")
                    .expect("required owner approval"),
            },
            _ => unreachable!("Clap validates the import operation"),
        };
        Ok(Self {
            operator_config: command
                .remove_one("operator-config")
                .expect("required configuration"),
            bundle: command.remove_one("bundle").expect("required bundle"),
            manifest_sha256: command
                .remove_one("manifest-sha256")
                .expect("required manifest digest"),
            capture_manifest: command
                .remove_one("capture-manifest")
                .expect("required capture manifest"),
            source_fence: command
                .remove_one("source-fence")
                .expect("required source fence"),
            source_fence_sha256: command
                .remove_one("source-fence-sha256")
                .expect("required source fence digest"),
            operation,
        })
    }
}

fn import_command() -> Parser {
    Parser::new(env!("CARGO_PKG_NAME"))
        .bin_name("checklist move import")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .arg(
            required_path("operator-config", "OPERATOR_CONFIG")
                .help("Exact local operator configuration on the isolated destination"),
        )
        .arg(required_path("bundle", "BUNDLE").help("Private, sealed move-bundle directory"))
        .arg(
            required_option("manifest-sha256", "MANIFEST_SHA256")
                .value_parser(sha256)
                .help("Independently approved SHA-256 of manifest.json"),
        )
        .arg(
            required_path("capture-manifest", "CAPTURE_MANIFEST")
                .help("Original protected Swift capture manifest committed to by 7Aa"),
        )
        .arg(
            required_path("source-fence", "SOURCE_FENCE")
                .help("Durable fence marker used by the exporter"),
        )
        .arg(
            required_option("source-fence-sha256", "SOURCE_FENCE_SHA256")
                .value_parser(sha256)
                .help("Approved digest of the exact marker supplied to the exporter"),
        )
        .subcommand(
            Parser::new("stage").about("Stage the exact capture in the isolated destination"),
        )
        .subcommand(
            Parser::new("project")
                .about("Project the sealed rows into an isolated read-only destination"),
        )
        .subcommand(
            Parser::new("link-identity")
                .about("Bind one proved legacy principal using a signed continuity receipt")
                .arg(required_path("link-receipt", "LINK_RECEIPT"))
                .arg(required_path(
                    "present-authority-signature",
                    "PRESENT_AUTHORITY_SIGNATURE",
                )),
        )
        .subcommand(
            Parser::new("promote")
                .about("Promote the independently verified destination with signed owner approval")
                .arg(required_path("verification", "VERIFICATION"))
                .arg(required_path("owner-approval", "OWNER_APPROVAL")),
        )
}

fn sha256(value: &str) -> Result<String, &'static str> {
    if value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        Ok(value.into())
    } else {
        Err("expected 64 lowercase SHA-256 digits")
    }
}

/// Call before the export-only `move` dispatcher. The sibling is the private
/// process entry point, with the destination profile read only on that host.
pub fn dispatch_import() -> Option<ExitCode> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(OsStr::new("move"))
        || args.next().as_deref() != Some(OsStr::new("import"))
    {
        return None;
    }
    let command = Arguments::try_parse_from(
        std::iter::once(OsString::from("checklist move import")).chain(args),
    )
    .unwrap_or_else(|error| error.exit());
    let result = std::env::current_exe().and_then(|cli| {
        let mut process = Command::new(cli.with_file_name("checklist-server"));
        process
            .arg("move-import")
            .arg("--operator-config")
            .arg(command.operator_config)
            .arg("--bundle")
            .arg(command.bundle)
            .arg("--manifest-sha256")
            .arg(command.manifest_sha256)
            .arg("--capture-manifest")
            .arg(command.capture_manifest)
            .arg("--source-fence")
            .arg(command.source_fence)
            .arg("--source-fence-sha256")
            .arg(command.source_fence_sha256);
        match command.operation {
            Operation::Stage => process.arg("stage"),
            Operation::Project => process.arg("project"),
            Operation::LinkIdentity {
                link_receipt,
                present_authority_signature,
            } => process
                .arg("link-identity")
                .arg("--link-receipt")
                .arg(link_receipt)
                .arg("--present-authority-signature")
                .arg(present_authority_signature),
            Operation::Promote {
                verification,
                owner_approval,
            } => process
                .arg("promote")
                .arg("--verification")
                .arg(verification)
                .arg("--owner-approval")
                .arg(owner_approval),
        };
        process.status()
    });
    Some(match result {
        Ok(status) if status.success() => ExitCode::SUCCESS,
        Ok(_) => ExitCode::FAILURE,
        Err(_) => {
            eprintln!("Checklist move import needs the installed private destination operator.");
            ExitCode::FAILURE
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn promotion_requires_exact_manifest_and_both_receipt_paths() {
        let arguments = [
            "import",
            "--bundle",
            "sealed",
            "--operator-config",
            "isolated",
            "--manifest-sha256",
            &"a".repeat(64),
            "--capture-manifest",
            "swift-capture.json",
            "--source-fence",
            "protected-marker",
            "--source-fence-sha256",
            &"b".repeat(64),
            "promote",
            "--verification",
            "verified",
            "--owner-approval",
            "approved",
        ];
        assert!(Arguments::try_parse_from(arguments).is_ok());
        for flag in ["--verification", "--owner-approval"] {
            let index = arguments.iter().position(|value| *value == flag).unwrap();
            let incomplete = arguments[..index].iter().chain(&arguments[index + 2..]);
            let error = Arguments::try_parse_from(incomplete).err().unwrap();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::MissingRequiredArgument
            );
        }
    }

    #[test]
    fn promotion_refuses_a_malformed_manifest_digest() {
        let marker_digest = "b".repeat(64);
        let arguments = [
            "import",
            "--bundle",
            "sealed",
            "--operator-config",
            "isolated",
            "--manifest-sha256",
            "unsealed",
            "--capture-manifest",
            "swift-capture.json",
            "--source-fence",
            "protected-marker",
            "--source-fence-sha256",
            &marker_digest,
            "promote",
            "--verification",
            "verified",
            "--owner-approval",
            "approved",
        ];
        let error = Arguments::try_parse_from(arguments).err().unwrap();
        assert_eq!(error.kind(), clap::error::ErrorKind::ValueValidation);
    }
}
