# Folio

<p align="left">
  [![CI](https://github.com/vantacorehq/folio/actions/workflows/ci.yml/badge.svg)](https://github.com/vantacorehq/folio/actions/workflows/ci.yml)
  ![Rust 2021](https://img.shields.io/badge/Rust-2021-DEA584?logo=rust&logoColor=white)
  ![License: MIT](https://img.shields.io/badge/License-MIT-8A7BDA)
</p>
<p align="center">
  <img src="docs/architecture.svg" alt="Double-entry ledger" width="100%">
</p>
An append-only double-entry journal in pure Rust.

Folio records balanced postings in exact integer minor units, protects encoded records with CRC-32, and rebuilds account state from a durable journal. It has no runtime dependencies.

## Quick start

```rust
use folio::{Journal, Posting, Side};

fn main() -> Result<(), std::io::Error> {
    let mut journal = Journal::open("books.fol")?;

    journal.post("invoice-19", "rent", &[
        Posting { account: "rent".into(), side: Side::Debit, amount: 1500 },
        Posting { account: "cash".into(), side: Side::Credit, amount: 1500 },
    ])?;

    journal.transfer("pay-vendor", "materials", "cash", "expense", 420)?;

    assert_eq!(journal.balance("cash"), -1920);
    assert_eq!(journal.trial(), 0);
    assert_eq!(journal.account_count(), 3);
    Ok(())
}
```

## Command-line interface

Folio includes a CLI for creating and inspecting a journal without writing an integration first. Amounts remain integer minor units; the CLI does not infer currency or decimal precision.

```bash
cargo run --release -- books.fol init
cargo run --release -- books.fol transfer invoice-19 rent cash expense 1500
cargo run --release -- books.fol accounts
cargo run --release -- books.fol balance cash
cargo run --release -- books.fol statement cash
cargo run --release -- books.fol verify
```

Transfers are idempotent by key. Repeating the same key and transaction body returns the original transaction ID; reusing that key with different details is rejected. `verify` replays the journal and reports transaction count, account count, and trial balance.

## Journal guarantees

- A transaction is rejected before writing unless total debits equal total credits.
- Postings use integer minor units (`u64`); account balances use `i128`.
- Repeating an idempotency key with the same body returns the original transaction id without appending a duplicate.
- CRC-32 (ISO-HDLC) protects encoded records against accidental corruption.
- Recovery discards an incomplete trailing record.
- New Unix journal files use owner-only `0600` permissions and sync the parent directory before accepting the first record.
- Append errors attempt durable rollback. If rollback cannot be confirmed, the handle is poisoned and must be reopened before further writes.
- Account-to-transaction indexes make statement reads proportional to that account's history rather than the entire journal.

## Query API

The public API includes:

- `post` and `transfer` for journal writes.
- `balance`, `accounts`, and `trial` for accounting totals.
- `statement` for ordered account history, transaction net movement, and running balances.
- `get` and `find_by_key` for transaction lookup.
- `sync` for an explicit durability barrier.

## Format limits

| Field | Constraint |
|---|---|
| Idempotency key | 1–128 bytes of printable, non-control UTF-8 |
| Memo | 0–512 bytes; Unicode control characters rejected |
| Account name | 1–128 bytes of printable, non-control UTF-8 |
| Postings per transaction | 1–1024 |
| Encoded record payload | 1 MiB maximum |

## Operating contract

- One process writes a journal file; cross-process locking is not provided.
- Currency is not encoded. The caller defines the unit and must not mix currencies in one journal.
- Zero amounts and unbalanced postings are rejected.
- Reversals are represented by a new transaction with opposite postings.
- After an I/O error, inspect `is_poisoned()`. A poisoned handle rejects writes with `Error::Poisoned`; reopen the journal to replay the durable file.

## Verification

```bash
cargo test --all-targets
cargo bench --bench journal
```

## License

MIT. See [LICENSE](LICENSE).
