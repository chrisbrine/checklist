use crate::{claude_peer as claude, codex_policy as codex};
use codex::{
    HostIdentity, Inspection, Load, Process, ProcessRole, ProcessScan, Queue, Refusal, Thread,
};
use serde_json::{Value, json};
use uuid::Uuid;

fn inspection(thread: Uuid) -> Inspection {
    let host = HostIdentity {
        pid: 99,
        started_at: 123,
        executable: "/Applications/Fixture.app/Contents/Resources/codex".into(),
        file_device: 43,
        file_inode: 4,
    };
    let scan = || ProcessScan {
        complete: true,
        host: Some(host.clone()),
        processes: vec![Process {
            role: ProcessRole::AppHost,
            arguments: vec!["app-server".into()],
            holds_rollout: true,
        }],
    };
    Inspection {
        thread: Thread {
            thread_id: thread,
            source: Some("vscode".into()),
            archived: false,
            selected: true,
            root: true,
        },
        registered_process: (host.pid, host.started_at),
        before_signing: scan(),
        signed_host: Some(host.clone()),
        queue: Queue::Empty,
        after_queue_read: scan(),
    }
}

#[test]
fn codex_freshness_and_route_gates() {
    assert!(std::hint::black_box(codex::ENABLED));
    assert!(std::hint::black_box(codex::OPEN_UNLOADED_THREADS));
    assert_eq!(codex::OPEN_COOLDOWN_SECONDS, 300);
    assert_eq!(codex::WAIT_SECONDS / codex::POLL_SECONDS, 4);
    let now = 20_000;
    let activated = 15_000;
    assert_eq!(codex::freshness(now - 3600, activated, now, true), Ok(()));
    assert_eq!(codex::freshness(now + 60, activated, now, true), Ok(()));
    assert_eq!(
        codex::freshness(activated, activated, activated, true),
        Ok(())
    );
    for (note, ordinary, refusal) in [
        (activated - 1, true, Refusal::PredatesActivation),
        (now - 3601, true, Refusal::TooOld),
        (now + 61, true, Refusal::FromFuture),
        (now, false, Refusal::IneligibleNote),
    ] {
        assert_eq!(
            codex::freshness(note, activated, now, ordinary),
            Err(refusal)
        );
    }

    assert_codex_route_gates();
}

fn assert_codex_route_gates() {
    let thread = Uuid::new_v4();
    assert!(codex::preflight(true, thread, &inspection(thread)).is_ok());
    assert_eq!(
        codex::preflight(false, thread, &inspection(thread)).err(),
        Some(Refusal::Disabled)
    );
    assert_eq!(
        codex::preflight(true, Uuid::new_v4(), &inspection(thread)).err(),
        Some(Refusal::WrongThread)
    );
    type Change = (fn(&mut Inspection), Refusal);
    let changes: [Change; 13] = [
        (
            |i| i.thread.source = Some("exec".into()),
            Refusal::WrongSource,
        ),
        (|i| i.thread.source = None, Refusal::WrongSource),
        (|i| i.thread.archived = true, Refusal::NotSelected),
        (|i| i.thread.selected = false, Refusal::NotSelected),
        (|i| i.thread.root = false, Refusal::Child),
        (
            |i| i.registered_process.1 += 1,
            Refusal::RegistrationUnproved,
        ),
        (|i| i.signed_host = None, Refusal::HostUnverified),
        (|i| i.before_signing.host = None, Refusal::HostMissing),
        (
            |i| i.before_signing.complete = false,
            Refusal::UnreadableProcess,
        ),
        (
            |i| i.after_queue_read.complete = false,
            Refusal::UnreadableProcess,
        ),
        (
            |i| i.after_queue_read.host.as_mut().unwrap().started_at += 1,
            Refusal::HostChanged,
        ),
        (|i| i.queue = Queue::Occupied, Refusal::QueueOccupied),
        (|i| i.queue = Queue::Unreadable, Refusal::QueueUnreadable),
    ];
    for (change, refusal) in changes {
        let mut input = inspection(thread);
        change(&mut input);
        assert_eq!(codex::preflight(true, thread, &input).err(), Some(refusal));
    }
}

#[test]
fn codex_replacement_cannot_queue_or_open_for_the_old_registration() {
    let thread = Uuid::new_v4();
    let original = inspection(thread);
    let accepted_host = codex::preflight(true, thread, &original).unwrap();
    for (pid, start) in [
        (accepted_host.pid + 1, accepted_host.started_at),
        (accepted_host.pid, accepted_host.started_at + 1),
    ] {
        let mut later = inspection(thread);
        for host in [
            &mut later.before_signing.host,
            &mut later.after_queue_read.host,
            &mut later.signed_host,
        ] {
            let host = host.as_mut().unwrap();
            host.pid = pid;
            host.started_at = start;
        }
        assert_eq!(
            codex::preflight(true, thread, &later).err(),
            Some(Refusal::RegistrationUnproved)
        );
        later.queue = Queue::Occupied;
        for scan in [&mut later.before_signing, &mut later.after_queue_read] {
            scan.processes[0].holds_rollout = false;
        }
        assert!(!codex::may_open(thread, &later, accepted_host, Some(30)));
        later.registered_process = (pid, start);
        assert!(!codex::may_open(thread, &later, accepted_host, Some(30)));
        assert!(codex::may_open(
            thread,
            &later,
            later.signed_host.as_ref().unwrap(),
            Some(30)
        ));
    }
}

#[test]
fn codex_process_refusals_and_unloaded_bound() {
    let thread = Uuid::new_v4();
    for (role, args, holds_rollout, reason) in [
        (
            ProcessRole::Exec,
            vec!["exec".into()],
            true,
            Refusal::ExecHolder,
        ),
        (
            ProcessRole::OtherCodex,
            vec!["--last".into()],
            false,
            Refusal::LastArgument,
        ),
        (
            ProcessRole::OtherCodex,
            vec![format!(
                "--thread={}",
                thread.to_string().to_ascii_uppercase()
            )],
            false,
            Refusal::ThreadArgument,
        ),
        (
            ProcessRole::Other,
            Vec::new(),
            true,
            Refusal::CompetingHolder,
        ),
    ] {
        let mut input = inspection(thread);
        let after = &mut input.after_queue_read;
        after.processes.push(Process {
            role,
            arguments: args,
            holds_rollout,
        });
        assert_eq!(codex::thread_load(after, thread, Some(90)), Load::Unknown);
        assert_eq!(
            codex::exec_observed(thread, after),
            reason != Refusal::CompetingHolder
        );
        assert_eq!(codex::preflight(true, thread, &input).err(), Some(reason));
    }
    assert_codex_unloaded_bound(thread);
}

fn assert_codex_unloaded_bound(thread: Uuid) {
    let mut input = inspection(thread);
    let after = &mut input.after_queue_read;
    assert_eq!(codex::thread_load(after, thread, Some(90)), Load::Loaded);
    after.processes[0].holds_rollout = false;
    assert_eq!(codex::thread_load(after, thread, None), Load::Unknown);
    assert_eq!(codex::thread_load(after, thread, Some(29)), Load::Unknown);
    assert_eq!(codex::thread_load(after, thread, Some(30)), Load::Unloaded);

    let good = format!("Queued message fixture-123 for thread {thread}.\n");
    assert_eq!(
        codex::observed_item(good.as_bytes(), thread),
        Some("fixture-123")
    );
    let wrong = format!(
        "Queued message fixture-123 for thread {}.\n",
        Uuid::new_v4()
    );
    let invalid = format!("Queued message bad/item for thread {thread}.\n");
    for bad in [wrong, invalid, format!("{good}\n")] {
        assert_eq!(codex::observed_item(bad.as_bytes(), thread), None);
    }
}

fn line(value: Value) -> Vec<u8> {
    format!("{value}\n").into_bytes()
}

#[test]
fn claude_uses_reserved_prompting_class_and_exact_peer_correlation() {
    let message = Uuid::new_v4();
    let envelope = claude::envelope("fixture <text>", message, "uds:/tmp/fixture.sock").unwrap();
    let value: Value = serde_json::from_slice(&envelope).unwrap();
    let content = value["message"]["content"].as_str().unwrap();
    assert!(content.contains("from-mode=\"prompting\""));
    assert!(content.contains("fixture &lt;text&gt;"));
    assert_eq!(value["msg_id"], message.to_string());
    assert!(claude::envelope("fixture", message, "tcp://127.0.0.1:8").is_none());
    assert!(claude::envelope("fixture", message, "uds:/tmp/../elsewhere").is_none());

    let peer = claude::Peer {
        pid: 44,
        uid: 501,
        started_at: 120,
    };
    let status = |original, status: &str| {
        line(json!({"type":"control","action":"peer_message_status",
        "orig_msg_id":original,"msg_id":message,"status":status}))
    };
    for word in ["held", "refused", "expired"] {
        let observed = claude::decode(&status(message, word), peer, peer, message, false);
        assert!(matches!(observed, Some(claude::Frame::Status(s)) if s == word));
    }
    assert!(claude::decode(&status(Uuid::new_v4(), "held"), peer, peer, message, true).is_none());
    assert!(claude::decode(&status(message, "accepted"), peer, peer, message, true).is_none());

    assert_claude_reply(peer, message);
}

fn assert_claude_reply(peer: claude::Peer, message: Uuid) {
    let reply = line(json!({"type":"user","message":{"role":"user","content":
        format!("<cross-session-message from=\"uds:/tmp/peer.sock\">\nCHECKLIST_REPLY {message}: fixture reply\n</cross-session-message>")}}));
    for wrong in [
        claude::Peer { pid: 45, ..peer },
        claude::Peer { uid: 502, ..peer },
        claude::Peer {
            started_at: 121,
            ..peer
        },
    ] {
        assert!(claude::decode(&reply, peer, wrong, message, true).is_none());
    }
    assert!(claude::decode(&reply, peer, peer, Uuid::new_v4(), true).is_none());
    assert!(claude::decode(&reply, peer, peer, message, false).is_none());
    assert!(matches!(claude::decode(&reply, peer, peer, message, true),
        Some(claude::Frame::Reply(s)) if s == "fixture reply"));
}
