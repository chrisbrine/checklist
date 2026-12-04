use super::{canonical_id, proof_refused};
use std::io;
use uuid::Uuid;

/// Verify the protected process's argv, never a provider-supplied launch label.
/// This accepts the qualified fresh-launch shapes only. Resume and other
/// lifecycle options need their own observed root contract before admission.
pub fn verify_launch_arguments(arguments: &[u8], launch_id: Uuid) -> io::Result<()> {
    let command = arguments.strip_suffix(&[0]).ok_or_else(proof_refused)?;
    let mut args = command.split(|byte| *byte == 0);
    if args.next().is_none_or(|executable| executable.is_empty()) {
        return Err(proof_refused());
    }
    let mut session = None;
    let mut output = None;
    let mut input = None;
    while let Some(arg) = args.next() {
        match arg {
            b"--" => break,
            b"--session-id" => set_once(&mut session, args.next())?,
            b"--output-format" => set_once(&mut output, args.next())?,
            b"--input-format" => set_once(&mut input, args.next())?,
            b"--setting-sources" | b"--allowedTools" | b"--mcp-config" => {
                args.next().ok_or_else(proof_refused)?;
            }
            b"-p"
            | b"--print"
            | b"--verbose"
            | b"--no-session-persistence"
            | b"--strict-mcp-config" => {}
            value if value.starts_with(b"-") => return Err(proof_refused()),
            _ => {}
        }
    }
    let session =
        std::str::from_utf8(session.ok_or_else(proof_refused)?).map_err(|_| proof_refused())?;
    if canonical_id(session)? != launch_id
        || output != Some(b"stream-json".as_slice())
        || input.is_some_and(|value| value != b"stream-json")
    {
        return Err(proof_refused());
    }
    Ok(())
}

fn set_once<'a>(field: &mut Option<&'a [u8]>, value: Option<&'a [u8]>) -> io::Result<()> {
    if field.is_some() {
        return Err(proof_refused());
    }
    *field = Some(value.ok_or_else(proof_refused)?);
    Ok(())
}
