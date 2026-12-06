![folio](banner.svg)

# folio

Append-only **double-entry journal** in pure Rust.

Amounts are minor units (`u64`). A transaction is written only when debits equal credits. Balances are debits minus credits (`i128`). The sum of every account in a journal this crate wrote is always 0.

## Features

- Strict double-entry: unbalanced transactions are rejected before any write
- Idempotency keys (same key + same body → original id, no write)
- CRC-32 protected records (ISO-HDLC)
- Torn-write recovery (trailing partial record is dropped)
- New journal creation syncs the parent directory on Unix before the first record is accepted
- Append errors attempt a durable rollback; if rollback cannot be confirmed, the handle is poisoned and must be reopened before further writes
- Simple transfer helper
- Lookup by id and by key
- Per-account statements with transaction-level net movement and running balances
- Account-to-transaction index: statement reads scale with that account's history, not the entire journal
- Zero dependencies

## Quick start

```rust
use folio::{Journal, Posting, Side};

let mut j = Journal::open("books.fol")?;

// Full control
j.post("invoice-19", "rent", &[
    Posting { account: "rent".into(), side: Side::Debit, amount: 1500 },
    Posting { account: "cash".into(), side: Side::Credit, amount: 1500 },
])?;

// Or the convenience transfer helper
j.transfer("pay-vendor", "materials", "cash", "expense", 420)?;

assert_eq!(j.balance("cash"), -1920);
assert_eq!(j.trial(), 0);
assert_eq!(j.account_count(), 3);

let txn = j.find_by_key("invoice-19").unwrap();
assert_eq!(txn.id, 1);

let statement = j.statement("cash")?;
for entry in statement {
    println!("{}: delta={} balance={}", entry.key, entry.delta, entry.balance);
}
```

## API highlights

| Method | Purpose |
|--------|---------|
| `open` | Open or create journal |
| `post` | Append balanced transaction with idempotency key |
| `transfer` | Two-leg convenience transfer |
| `balance` / `accounts` / `trial` | Query balances |
| `statement` | Ordered account history with net movement and running balance |
| `get` / `find_by_key` | Lookup transactions |
| `sync` | Force durable write |

## Format limits

- Idempotency key: 1–128 bytes of printable, non-control UTF-8
- Memo: 0–512 bytes; Unicode control characters are rejected
- Account name: 1–128 bytes of printable, non-control UTF-8
- Postings per transaction: 1–1024
- Encoded record payload: at most 1 MiB

## Rules

- One process writes the file. There is no lock.
- Check `is_poisoned()` after an I/O failure. A poisoned handle rejects further writes with `Error::Poisoned`; reopen the journal to replay and repair the durable file.
- Currency is not stored (caller decides the unit).
- To reverse something, post the opposite transaction under a new key.
- Zero amounts and unbalanced postings are rejected.

## Build

```sh
cargo test
```

## License

MIT
