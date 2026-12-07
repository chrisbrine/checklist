use super::*;

#[test]
fn mac_supervisor_claude_requires_the_signed_desktop_and_every_helper() {
    let worker = Process::fixture(42, 31, (12, 99));
    let helper = Process::fixture(31, 20, (11, 88));
    let desktop = Process::fixture(20, 1, (10, 77));
    let read_parent = |process: Process| {
        [helper, desktop]
            .into_iter()
            .find(|parent| process.is_child_of(*parent))
    };
    let role = |pid, image| {
        matches!(
            (pid, image),
            (31, ClaudeImage::Helper) | (20, ClaudeImage::Desktop)
        )
    };
    let verify = |unsigned| {
        lineage(worker, [1; 20], read_parent, |pid, image| {
            (Some(pid) != unsigned && role(pid, image)).then_some([2; 20])
        })
    };
    assert_eq!(verify(None).unwrap().len(), 3);
    assert!(verify(Some(20)).is_none(), "unsigned or wrong team app");
    assert!(verify(Some(31)).is_none(), "unsigned or wrong team helper");
}

#[test]
fn mac_supervisor_standalone_cli_without_the_desktop_keeps_refusing() {
    let cli = Process::fixture(42, 31, (12, 99));
    assert!(lineage(cli, [1; 20], |_| None, |_, _| Some([2; 20])).is_none());
}
