//! CL-714: job workers wake for their own queues and lease deadlines. Migration
//! 070235 routes committed ready writes by kind; workers read when their lanes next
//! fall due and recover lost wakes from durable rows. The benchmark compares the
//! legacy polling loop with the routed driver under one workload; it runs on demand:
//! `cargo test -p checklist-difftest --test job_wakeups -- --ignored --nocapture`.
#[path = "job_wakeups/bench.rs"]
mod bench;
#[path = "job_wakeups/bench_stats.rs"]
mod bench_stats;
#[path = "job_wakeups/bench_workers.rs"]
mod bench_workers;
#[path = "job_wakeups/deletion.rs"]
mod deletion;
#[path = "job_wakeups/due_health.rs"]
mod due_health;
#[path = "job_wakeups/horizon.rs"]
mod horizon;
#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[path = "job_wakeups/notify.rs"]
mod notify;
#[path = "job_wakeups/recovery.rs"]
mod recovery;
#[path = "job_wakeups/support.rs"]
mod support;

#[tokio::test]
async fn commits_notify_each_ready_kind_once() {
    notify::commits_notify_each_ready_kind_once().await;
}

#[tokio::test]
async fn leases_and_terminal_states_stay_silent() {
    notify::leases_and_terminal_states_stay_silent().await;
}

#[tokio::test]
async fn deferrals_and_retries_notify_their_future_availability() {
    notify::deferrals_and_retries_notify_their_future_availability().await;
}

#[tokio::test]
async fn the_horizon_reads_ready_retry_and_lease_times() {
    horizon::the_horizon_reads_ready_retry_and_lease_times().await;
}

#[tokio::test]
async fn operation_jobs_route_to_the_lane_of_their_method() {
    horizon::operation_jobs_route_to_the_lane_of_their_method().await;
}

#[tokio::test]
async fn claims_keep_their_order_and_fence() {
    horizon::claims_keep_their_order_and_fence().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_enqueue_during_sleep_wakes_its_lane_at_once() {
    recovery::an_enqueue_during_sleep_wakes_its_lane_at_once().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn future_jobs_and_retries_are_claimed_when_due() {
    recovery::future_jobs_and_retries_are_claimed_when_due().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_orphaned_lease_is_claimed_when_it_expires() {
    recovery::an_orphaned_lease_is_claimed_when_it_expires().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_notification_is_recovered_by_the_fallback() {
    recovery::a_lost_notification_is_recovered_by_the_fallback().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_listener_disconnect_sweeps_every_lane() {
    recovery::a_listener_disconnect_sweeps_every_lane().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restarted_worker_resumes_due_and_orphaned_work() {
    recovery::a_restarted_worker_resumes_due_and_orphaned_work().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workers_share_a_lane_without_duplicate_effects() {
    recovery::workers_share_a_lane_without_duplicate_effects().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn other_queues_do_not_wake_a_lane() {
    recovery::other_queues_do_not_wake_a_lane().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "measurement: several minutes; run with --ignored --nocapture"]
async fn legacy_and_routed_under_one_workload() {
    bench::legacy_and_routed_under_one_workload().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_parked_job_sleeps_until_it_is_unparked() {
    deletion::a_parked_job_sleeps_until_it_is_unparked().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deletion_follower_wakes_when_its_head_ends_elsewhere() {
    deletion::a_deletion_follower_wakes_when_its_head_ends_elsewhere().await;
}

#[tokio::test]
async fn the_due_check_keeps_its_state_without_notes() {
    due_health::the_due_check_keeps_its_state_without_notes().await;
}
