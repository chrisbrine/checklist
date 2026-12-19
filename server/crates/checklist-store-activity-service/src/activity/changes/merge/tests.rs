use super::*;

fn key(seq: i64) -> CandidateKey {
    (seq, OffsetDateTime::UNIX_EPOCH)
}

struct MockSource<'a> {
    projects: &'a [Vec<i64>],
    calls: usize,
    rows_read: usize,
}

impl CandidateSource for MockSource<'_> {
    async fn fetch(
        &mut self,
        reqs: &[ProbeReq],
        upper_seq: i64,
    ) -> Result<Vec<(usize, CandidateKey)>, ReadError> {
        self.calls += 1;
        let mut out = Vec::new();
        for &(idx, after, limit) in reqs {
            let slice = &self.projects[idx];
            let taken = slice
                .iter()
                .copied()
                .filter(|&s| s > after && s <= upper_seq)
                .take(limit as usize);
            out.extend(taken.map(|s| (idx, key(s))));
        }
        self.rows_read += out.len();
        Ok(out)
    }
}

fn run_oracle_merge(
    projects: &[Vec<i64>],
    after_seq: i64,
    head_seq: i64,
    budget: usize,
) -> (Vec<i64>, usize, usize) {
    let mut source = MockSource {
        projects,
        calls: 0,
        rows_read: 0,
    };
    let got = {
        let mut fut = std::pin::pin!(merge_project_keys(
            projects.len(),
            after_seq,
            head_seq,
            budget,
            &mut source,
        ));
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        match fut.as_mut().poll(&mut cx) {
            std::task::Poll::Ready(res) => res.unwrap(),
            std::task::Poll::Pending => panic!("mock source never pends"),
        }
    };
    let seqs: Vec<i64> = got.into_iter().map(|k| k.0).collect();
    let mut oracle: Vec<i64> = projects
        .iter()
        .flatten()
        .copied()
        .filter(|&s| s > after_seq && s <= head_seq)
        .collect();
    oracle.sort_unstable();
    oracle.truncate(budget);
    assert_eq!(seqs, oracle);
    (seqs, source.calls, source.rows_read)
}

#[test]
fn merges_64_interleaved_projects_in_one_bounded_probe() {
    let mut projects = vec![Vec::new(); 64];
    for i in 0..25_600i64 {
        projects[(i % 64) as usize].push(i + 1);
    }
    let (seqs, calls, rows_read) = run_oracle_merge(&projects, 0, 25_600, 400);
    assert_eq!(seqs.len(), 400);
    assert_eq!(calls, 1);
    assert_eq!(rows_read, 512);
}

#[test]
fn merges_64_reverse_ordered_projects_with_bounded_rows() {
    let mut projects = vec![Vec::new(); 64];
    for (p, slot) in projects.iter_mut().enumerate() {
        let base = (63 - p) as i64 * 400;
        *slot = (1..=400).map(|n| base + n).collect();
    }
    let (seqs, calls, rows_read) = run_oracle_merge(&projects, 0, 25_600, 400);
    assert_eq!(seqs.len(), 400);
    assert!(calls <= 5, "expected <=5 calls, got {calls}");
    assert!(rows_read <= 1_000, "expected <=1000 rows, got {rows_read}");
}

#[test]
fn merges_single_busy_project_among_64_in_two_calls() {
    let mut projects = vec![Vec::new(); 64];
    projects[37] = (1..=2_000).collect();
    let (seqs, calls, rows_read) = run_oracle_merge(&projects, 0, 2_000, 400);
    assert_eq!(seqs.len(), 400);
    assert_eq!(calls, 2);
    assert_eq!(rows_read, 400);
}

#[test]
fn merges_sparse_and_bursty_projects_exactly() {
    let mut projects = vec![Vec::new(); 64];
    projects[2] = (1..=55).collect();
    projects[19] = (56..=110).collect();
    projects[44] = vec![111, 115, 200, 205];
    projects[61] = (112..=199).filter(|s| *s != 115).collect();
    let (seqs, _, rows_read) = run_oracle_merge(&projects, 0, 500, 150);
    assert_eq!(seqs.len(), 150);
    assert!(rows_read <= 400, "rows_read={rows_read}");
}

#[test]
fn crosses_large_empty_seq_gap_with_expanding_bands() {
    let mut projects = vec![Vec::new(); 64];
    for p in 0..8usize {
        projects[p * 8] = (0..10).map(|k| 400_000 + k * 8 + p as i64).collect();
    }
    let (seqs, calls, rows_read) = run_oracle_merge(&projects, 0, 500_000, 50);
    assert_eq!(seqs.len(), 50);
    assert!(calls <= 6, "calls={calls}");
    assert!(rows_read <= 120, "rows_read={rows_read}");
}
