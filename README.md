<p align="center">
  <img src="banner.svg" alt="Folio — append-only double-entry journal" width="100%">
</p>

# Folio

**An append-only double-entry journal in pure Rust.**

Folio records balanced postings in exact minor units, protects records with CRC-32, and rebuilds account state from a durable journal. It is dependency-free and designed around deterministic accounting semantics rather than floating-point amounts.

## Quick start

```rust
use folio::{Journal, Posting, Side};

let mut journal = Journal::open("books.fol")?;

journal.post("invoice-19", "rent", &[
    Posting { account: "rent".into(), side: Side::Debit, amount: 1500 },
    Posting { account: "cash".into(), side: Side::Credit, amount: 1500 },
])?;

journal.transfer("pay-vendor", "materials", "cash", "expense", 420)?;

assert_eq!(journal.balance("cash"), -1920);
assert_eq!(journal.trial(), 0);
assert_eq!(journal.account_count(), 3);

let transaction = journal.find_by_key("invoice-19").unwrap();
assert_eq!(transaction.id, 1);
# Ok::<(), std::io::Error>(())
```

## Journal guarantees

- **Balanced writes:** a transaction is rejected before any write unless total debits equal total credits.
- **Exact amounts:** postings use integer minor units (`u64`); balances use `i128`.
- **Idempotency:** the same key and same body returns the original transaction id without appending a duplicate.
- **Record integrity:** CRC-32 (ISO-HDLC) protects encoded records.
- **Torn-write recovery:** an incomplete trailing record is discarded during recovery.
- **Private durable creation:** new Unix journals use owner-only `0600` permissions and sync the parent directory before accepting the first record.
- **Failure containment:** append errors attempt durable rollback. If rollback cannot be confirmed, the handle is poisoned and must be reopened before further writes.
- **Indexed statements:** account-to-transaction indexing makes statement reads proportional to that account's history rather than the entire journal.

## Query model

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
| Encoded record payload | Maximum 1 MiB |

## Operating contract

- One process writes a journal file; cross-process locking is not provided.
- Currency is not encoded. The caller defines the unit and must not mix currencies in one journal.
- Zero amounts and unbalanced postings are rejected.
- Reversals are represented by a new transaction containing the opposite postings.
- After an I/O error, inspect `is_poisoned()`. A poisoned handle rejects writes with `Error::Poisoned`; reopen the journal to replay and repair the durable file.

## Verification

```bash
cargo test
```

## License

MIT. See [LICENSE](LICENSE).
