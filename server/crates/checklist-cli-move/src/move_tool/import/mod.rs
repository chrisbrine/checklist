//! Command-line argument boundary for the private destination operator.

use crate::{required_option, required_path};
use clap::{ArgMatches, Command as Parser};
use std::{
    ffi::{OsStr, OsString},
    process::{Command, ExitCode},
};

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
    let matches = import_command()
        .try_get_matches_from(std::iter::once(OsString::from("checklist move import")).chain(args))
        .unwrap_or_else(|error| error.exit());
    let args = private_args(matches);
    let result = std::env::current_exe().and_then(|cli| {
        Command::new(cli.with_file_name("checklist-server"))
            .args(args)
            .status()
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

fn private_args(mut matches: ArgMatches) -> Vec<OsString> {
    let (operation, operands) = matches
        .remove_subcommand()
        .expect("required import operation");
    let mut args = vec!["move-import".into()];
    args.extend(validated_flags(&matches));
    args.push(operation.into());
    args.extend(validated_flags(&operands));
    args
}

fn validated_flags(matches: &ArgMatches) -> impl Iterator<Item = OsString> + '_ {
    matches.ids().flat_map(|id| {
        let name = id.as_str();
        let value = matches
            .get_raw(name)
            .and_then(|mut values| values.next())
            .expect("validated option value");
        [format!("--{name}").into(), value.to_os_string()]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_operator_receives_normalized_args_after_clap_validation() {
        let args = private_args(
            import_command()
                .try_get_matches_from([
                    "import",
                    "--bundle=sealed",
                    "--operator-config=isolated",
                    "--manifest-sha256",
                    &"a".repeat(64),
                    "--capture-manifest",
                    "swift-capture.json",
                    "--source-fence",
                    "marker",
                    "--source-fence-sha256",
                    &"b".repeat(64),
                    "promote",
                    "--verification=verified",
                    "--owner-approval",
                    "approved",
                ])
                .unwrap(),
        );
        assert_eq!(args[0], "move-import");
        assert!(args.windows(2).any(|pair| pair == ["--bundle", "sealed"]));
        let promote = args
            .iter()
            .position(|argument| argument == "promote")
            .unwrap();
        assert!(
            args[promote..]
                .windows(2)
                .any(|pair| pair == ["--verification", "verified"])
        );
        assert!(
            args[promote..]
                .windows(2)
                .any(|pair| pair == ["--owner-approval", "approved"])
        );
    }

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
        assert!(import_command().try_get_matches_from(arguments).is_ok());
        for flag in ["--verification", "--owner-approval"] {
            let index = arguments.iter().position(|value| *value == flag).unwrap();
            let incomplete = arguments[..index].iter().chain(&arguments[index + 2..]);
            let error = import_command()
                .try_get_matches_from(incomplete)
                .err()
                .unwrap();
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
        let error = import_command()
            .try_get_matches_from(arguments)
            .err()
            .unwrap();
        assert_eq!(error.kind(), clap::error::ErrorKind::ValueValidation);
    }
}
