//! Bind-mount path selection for container workspace host-path resolution.

use serde::Deserialize;

/// One entry of `docker inspect` `.Mounts`.
#[derive(Deserialize)]
pub(super) struct Mount {
    /// Docker mount type (e.g. `"bind"` or `"volume"`).
    #[serde(rename = "Type")]
    pub(super) kind: String,
    /// Host source path of the mount.
    #[serde(rename = "Source")]
    pub(super) source: String,
    /// Container destination path of the mount.
    #[serde(rename = "Destination")]
    pub(super) destination: String,
}

/// The bind mount whose destination is the longest component prefix of `workspace`, and
/// the rest of the path beneath it. A longer mount of another type shadows a bind, so
/// it returns `None` rather than falling back.
pub(super) fn choose<'a>(mounts: &'a [Mount], workspace: &'a str) -> Option<(&'a str, &'a str)> {
    if !canonical(workspace) {
        return None;
    }
    let beneath = |mount: &'a Mount| {
        let destination = mount.destination.trim_end_matches('/');
        let rest = workspace.strip_prefix(destination)?;
        (rest.is_empty() || rest.starts_with('/')).then(|| (mount, rest.trim_start_matches('/')))
    };
    let (mount, rest) = mounts
        .iter()
        .filter(|mount| canonical(&mount.destination))
        .filter_map(beneath)
        .max_by_key(|(mount, _)| mount.destination.len())?;
    if mount.kind != "bind" || !canonical(&mount.source) || mount.source == "/" {
        return None;
    }
    Some((&mount.source, rest))
}

/// An absolute path with no empty, `.` or `..` part and no trailing slash, or `/`.
fn canonical(path: &str) -> bool {
    path == "/"
        || path.strip_prefix('/').is_some_and(|rest| {
            !rest.contains('\0') && rest.split('/').all(|part| !matches!(part, "" | "." | ".."))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mount(kind: &str, source: &str, destination: &str) -> Mount {
        Mount {
            kind: kind.into(),
            source: source.into(),
            destination: destination.into(),
        }
    }

    #[test]
    fn the_longest_bind_prefix_is_chosen() {
        let mounts = [
            mount("bind", "/srv/ai", "/"),
            mount("bind", "/srv/ai/workspaces", "/workspaces"),
            mount("bind", "/srv/other", "/workspacesX"),
        ];
        assert_eq!(
            choose(&mounts, "/workspaces/game"),
            Some(("/srv/ai/workspaces", "game"))
        );
        assert_eq!(choose(&mounts, "/workspaces").unwrap().1, "");
        assert_eq!(choose(&mounts, "/workspacesX/a").unwrap().0, "/srv/other");
        assert_eq!(choose(&mounts, "/home/x"), Some(("/srv/ai", "home/x")));
    }

    #[test]
    fn a_shadowing_volume_or_a_non_canonical_path_is_refused() {
        let mounts = [
            mount("bind", "/srv/ai/workspaces", "/workspaces"),
            mount(
                "volume",
                "/var/lib/docker/volumes/x/_data",
                "/workspaces/game",
            ),
            mount("bind", "/srv/ai/../etc", "/etc"),
        ];
        for workspace in [
            "/workspaces/game",
            "/workspaces/game/sub",
            "/etc/x",
            "/workspaces/../etc",
            "/workspaces//game",
            "workspaces/game",
            "/nowhere",
        ] {
            assert_eq!(choose(&mounts, workspace), None, "{workspace}");
        }
    }
}
