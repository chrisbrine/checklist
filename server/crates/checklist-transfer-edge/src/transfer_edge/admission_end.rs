use super::Error;
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

#[derive(Clone, Copy)]
pub(super) struct EndPolicy {
    pub(super) round_timeout: Duration,
    pub(super) retry_delays: &'static [Duration],
}

pub(super) const END_POLICY: EndPolicy = EndPolicy {
    round_timeout: Duration::from_secs(10),
    retry_delays: &[
        Duration::from_millis(250),
        Duration::from_millis(500),
        Duration::from_millis(1000),
    ],
};

pub(super) async fn finish_admission_with<F, Fut>(
    admission_id: Uuid,
    grant_id: Uuid,
    deadline: Instant,
    policy: EndPolicy,
    mut end_fn: F,
) -> bool
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<(), Error>>,
{
    let total_rounds = policy.retry_delays.len() + 1;
    for round in 0..total_rounds {
        let reason = match tokio::time::timeout(policy.round_timeout, end_fn()).await {
            Ok(Ok(())) => return true,
            Ok(Err(err)) => err.to_string(),
            Err(_) => "timed out".to_owned(),
        };
        let Some(&delay) = policy.retry_delays.get(round) else {
            eprintln!(
                "Checklist transfer edge: failed to end admission {admission_id} (grant {grant_id}) after {total_rounds} rounds: {reason}"
            );
            return false;
        };
        if Instant::now() >= deadline {
            eprintln!(
                "Checklist transfer edge: admission {admission_id} (grant {grant_id}) expired before end succeeded: {reason}"
            );
            return false;
        }
        eprintln!(
            "Checklist transfer edge: end admission {admission_id} (grant {grant_id}) round {}/{} failed ({reason}); retrying in {}ms",
            round + 1,
            total_rounds,
            delay.as_millis(),
        );
        tokio::time::sleep(delay).await;
    }
    false
}
