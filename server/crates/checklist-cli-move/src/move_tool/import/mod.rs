//! Command-line argument boundary for the private destination operator.

use clap::{Parser, Subcommand};
use std::{
    ffi::{OsStr, OsString},
    path::PathBuf,
    process::{Command, ExitCode},
};

#[derive(Parser)]
#[command(bin_name = "checklist move import")]
struct Arguments {
    /// Exact local operator configuration on the isolated destination.
    #[arg(long)]
    operator_config: PathBuf,
    /// Private, sealed move-bundle directory.
    #[arg(long)]
    bundle: PathBuf,
    /// Independently approved SHA-256 of manifest.json.
    #[arg(long, value_parser = sha256)]
    manifest_sha256: String,
    /// Original protected Swift capture manifest committed to by 7Aa.
    #[arg(long)]
    capture_manifest: PathBuf,
    /// Durable fence marker used by the exporter.
    #[arg(long)]
    source_fence: PathBuf,
    /// Approved digest of the exact marker supplied to the exporter.
    #[arg(long, value_parser = sha256)]
    source_fence_sha256: String,
    #[command(subcommand)]
    operation: Operation,
}

#[derive(Subcommand)]
enum Operation {
    /// Stage or resume the exact capture.
    Stage,
    /// Project the sealed rows into an isolated read-only destination.
    Project,
    /// Bind one proved legacy principal using a signed continuity receipt.
    LinkIdentity {
        #[arg(long)]
        link_receipt: PathBuf,
        #[arg(long)]
        present_authority_signature: PathBuf,
    },
    /// Promote the independently verified destination with signed owner approval.
    Promote {
        #[arg(long)]
        verification: PathBuf,
        #[arg(long)]
        owner_approval: PathBuf,
    },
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
    let command =
        Arguments::parse_from(std::iter::once(OsString::from("checklist move import")).chain(args));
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
