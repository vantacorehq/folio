use folio::Journal;
use std::hint::black_box;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const RECORDS: u64 = 1_000;
const ROUNDS: usize = 21;
const BALANCE_OPS: usize = 100_000;

fn path() -> PathBuf {
    std::env::temp_dir().join(format!("folio-bench-{}.wal", std::process::id()))
}

fn percentile(samples: &mut [Duration], p: usize) -> Duration {
    samples.sort_unstable();
    samples[((samples.len() - 1) * p).div_ceil(100)]
}

fn report(name: &str, operations: usize, samples: Vec<Duration>) {
    let mut ordered = samples;
    let p50 = percentile(&mut ordered, 50);
    let p99 = percentile(&mut ordered, 99);
    println!(
        "{name}: throughput_p50={:.0} ops/s latency_p50={:.3} us/op latency_p99={:.3} us/op",
        operations as f64 / p50.as_secs_f64(),
        p50.as_secs_f64() * 1e6 / operations as f64,
        p99.as_secs_f64() * 1e6 / operations as f64,
    );
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = path();
    let _ = std::fs::remove_file(&path);
    {
        let mut journal = Journal::open(&path)?;
        for index in 0..RECORDS {
            journal.transfer(
                &format!("bench-{index}"),
                "deterministic benchmark transaction",
                "cash",
                "expense",
                index + 1,
            )?;
        }
        journal.sync()?;
    }

    let mut reopen = Vec::with_capacity(ROUNDS);
    for _ in 0..ROUNDS {
        let started = Instant::now();
        let journal = Journal::open(&path)?;
        assert_eq!(journal.len(), RECORDS as usize);
        assert_eq!(journal.trial(), 0);
        reopen.push(started.elapsed());
        black_box(journal);
    }
    report("journal-replay", RECORDS as usize, reopen);

    let mut statement = Vec::with_capacity(ROUNDS);
    for _ in 0..ROUNDS {
        let journal = Journal::open(&path)?;
        let started = Instant::now();
        let rows = journal.statement("cash")?;
        assert_eq!(rows.len(), RECORDS as usize);
        statement.push(started.elapsed());
        black_box(rows);
    }
    report("account-statement", RECORDS as usize, statement);

    let journal = Journal::open(&path)?;
    let mut balance = Vec::with_capacity(ROUNDS);
    for _ in 0..ROUNDS {
        let started = Instant::now();
        for _ in 0..BALANCE_OPS {
            black_box(journal.balance("cash"));
        }
        balance.push(started.elapsed());
    }
    report("balance-lookup", BALANCE_OPS, balance);
    std::fs::remove_file(path)?;
    Ok(())
}
