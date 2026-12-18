const ALWAYS_FORBIDDEN: &str = "\
Bearer \nagent.access.\nowner.access.\nmachine.access.\nclaim_token\n-----BEGIN \n\
/home/\n/Users/\n/workspaces/\n/tmp/\n\
a3854aea-\ne2272b3e-\n3fd8b26a-\n2160e2eb-\nCL-T155";

pub(super) fn verify_sanitized(text: &str, extra_forbidden: &[&str]) -> Result<(), String> {
    for pattern in ALWAYS_FORBIDDEN
        .lines()
        .chain(extra_forbidden.iter().copied())
    {
        if !pattern.is_empty() && text.contains(pattern) {
            return Err(format!("sanitizer blocked forbidden pattern: {pattern}"));
        }
    }
    Ok(())
}
