use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

fn journal_path() -> PathBuf {
    std::env::temp_dir().join(format!(
        "folio-cli-{}-{}.wal",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

fn run(path: &PathBuf, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_folio"))
        .arg(path)
        .args(args)
        .output()
        .expect("run folio CLI")
}

#[test]
fn cli_initializes_posts_idempotently_and_reads_account_history() {
    let path = journal_path();
    let result = run(&path, &["init"]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );

    let first = run(
        &path,
        &[
            "transfer",
            "invoice-42",
            "settlement",
            "cash",
            "revenue",
            "1250",
        ],
    );
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert!(String::from_utf8_lossy(&first.stdout).contains("transaction=1"));

    let retry = run(
        &path,
        &[
            "transfer",
            "invoice-42",
            "settlement",
            "cash",
            "revenue",
            "1250",
        ],
    );
    assert!(
        retry.status.success(),
        "{}",
        String::from_utf8_lossy(&retry.stderr)
    );
    assert!(String::from_utf8_lossy(&retry.stdout).contains("transaction=1"));

    let cash = run(&path, &["balance", "cash"]);
    assert_eq!(String::from_utf8_lossy(&cash.stdout).trim(), "-1250");

    let revenue = run(&path, &["statement", "revenue"]);
    let statement = String::from_utf8_lossy(&revenue.stdout);
    assert!(statement.contains("invoice-42"));
    assert!(statement.contains("1250"));

    let verified = run(&path, &["verify"]);
    assert!(
        verified.status.success(),
        "{}",
        String::from_utf8_lossy(&verified.stderr)
    );
    assert!(String::from_utf8_lossy(&verified.stdout)
        .contains("valid transactions=1 accounts=2 trial=0"));

    let _ = std::fs::remove_file(path);
}

#[test]
fn cli_sync_forces_a_durability_barrier() {
    let path = journal_path();
    assert!(run(&path, &["init"]).status.success());
    let transfer = run(
        &path,
        &["transfer", "sync-key", "sync-test", "cash", "income", "50"],
    );
    assert!(transfer.status.success());
    let synced = run(&path, &["sync"]);
    assert!(
        synced.status.success(),
        "{}",
        String::from_utf8_lossy(&synced.stderr)
    );
    assert!(String::from_utf8_lossy(&synced.stdout).contains("synced transactions=1"));
    let _ = std::fs::remove_file(path);
}

#[test]
fn cli_rejects_zero_amount_and_unknown_command() {
    let path = journal_path();
    let initialized = run(&path, &["init"]);
    assert!(initialized.status.success());

    let zero = run(&path, &["transfer", "zero", "memo", "a", "b", "0"]);
    assert!(!zero.status.success());
    assert!(String::from_utf8_lossy(&zero.stderr).contains("amount is zero"));

    let unknown = run(&path, &["drop-database"]);
    assert_eq!(unknown.status.code(), Some(2));

    let _ = std::fs::remove_file(path);
}

#[test]
fn read_only_commands_do_not_create_missing_journals() {
    let path = journal_path();
    let missing = run(&path, &["balance", "cash"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(!path.exists());
}
