//! Double-entry journal.
//!
//! Amounts are minor units. A transaction is appended only when the debits
//! equal the credits. Account balances are debits minus credits, so the sum
//! of every account is zero.
//!
//! One process writes the file. There is one currency, chosen by the caller,
//! and it is not stored.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 4] = b"FOL1";
const MAX_KEY: usize = 128;
const MAX_MEMO: usize = 512;
const MAX_ACCOUNT: usize = 128;
const MAX_POSTINGS: usize = 1024;
const MAX_RECORD: usize = 1024 * 1024;

/// Which side of the account a posting hits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Debit,
    Credit,
}

/// One leg of a transaction. `amount` is a positive number of minor units.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Posting {
    pub account: String,
    pub side: Side,
    pub amount: u64,
}

/// A transaction that was appended. `id` starts at 1, in file order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Txn {
    pub id: u64,
    pub key: String,
    pub memo: String,
    pub postings: Vec<Posting>,
}

/// One transaction's net movement for an account, with its resulting balance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountEntry {
    pub txn_id: u64,
    pub key: String,
    pub memo: String,
    /// Positive for net debit, negative for net credit.
    pub delta: i128,
    /// Account balance immediately after this transaction.
    pub balance: i128,
}

/// Why `post` or `open` refused.
#[derive(Debug)]
pub enum Error {
    EmptyKey,
    BadKey,
    KeyTooLong,
    BadMemo,
    MemoTooLong,
    BadAccount,
    NoPostings,
    ZeroAmount,
    TooManyPostings,
    Unbalanced { debit: u128, credit: u128 },
    IdempotencyConflict { id: u64 },
    Overflow,
    Corrupt,
    Poisoned,
    Io(std::io::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::EmptyKey => write!(f, "empty idempotency key"),
            Error::BadKey => write!(f, "idempotency key is not a printable token"),
            Error::KeyTooLong => write!(f, "idempotency key longer than {MAX_KEY}"),
            Error::BadMemo => write!(f, "memo is not printable"),
            Error::MemoTooLong => write!(f, "memo longer than {MAX_MEMO}"),
            Error::BadAccount => write!(f, "account name is empty or not printable"),
            Error::NoPostings => write!(f, "transaction has no postings"),
            Error::ZeroAmount => write!(f, "posting amount is zero"),
            Error::TooManyPostings => write!(f, "more than {MAX_POSTINGS} postings"),
            Error::Unbalanced { debit, credit } => {
                write!(f, "unbalanced: debit {debit} credit {credit}")
            }
            Error::IdempotencyConflict { id } => {
                write!(f, "idempotency key already used by transaction {id}")
            }
            Error::Overflow => write!(f, "balance overflow"),
            Error::Corrupt => write!(f, "journal corrupt"),
            Error::Poisoned => write!(f, "journal handle is poisoned; reopen it before writing"),
            Error::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

#[cfg(unix)]
fn sync_parent_directory(path: &Path) -> Result<(), Error> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(not(unix))]
fn sync_parent_directory(_path: &Path) -> Result<(), Error> {
    // Portable directory-handle durability is not exposed by std on every
    // supported platform.
    Ok(())
}

#[cfg(unix)]
fn create_new_file(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;

    OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn create_new_file(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)
}

/// Append-only journal at `path`.
pub struct Journal {
    path: PathBuf,
    file: File,
    txns: Vec<Txn>,
    balances: BTreeMap<String, i128>,
    by_key: BTreeMap<String, u64>,
    by_account: BTreeMap<String, Vec<usize>>,
    poisoned: bool,
}

impl Journal {
    /// Open a journal, or create one. A trailing partial record is dropped.
    /// A checksum mismatch is [`Error::Corrupt`] and the file is left as it is.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        let path = path.as_ref();
        let (mut file, created) = match create_new_file(path) {
            Ok(file) => (file, true),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let file = OpenOptions::new().read(true).write(true).open(path)?;
                (file, false)
            }
            Err(error) => return Err(Error::Io(error)),
        };
        if created || file.metadata()?.len() == 0 {
            // Retry the directory barrier for a zero-length file left behind
            // by an earlier open whose directory sync failed.
            sync_parent_directory(path)?;
        }
        let mut file_len = file.metadata()?.len();
        if file_len == 0 {
            file.write_all(MAGIC)?;
            file.sync_data()?;
            file_len = MAGIC.len() as u64;
        }
        let parsed = parse_file(&mut file, file_len)?;
        if parsed.consumed < file_len {
            file.set_len(parsed.consumed)?;
            file.sync_data()?;
        }
        file.seek(SeekFrom::Start(parsed.consumed))?;
        Ok(Journal {
            path: path.to_path_buf(),
            file,
            txns: parsed.txns,
            balances: parsed.balances,
            by_key: parsed.by_key,
            by_account: parsed.by_account,
            poisoned: false,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// True when an I/O failure prevented reliable rollback of the last append.
    /// Reopen the journal from `path()` before attempting another write.
    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    pub fn len(&self) -> usize {
        self.txns.len()
    }

    pub fn is_empty(&self) -> bool {
        self.txns.is_empty()
    }

    pub fn txns(&self) -> &[Txn] {
        &self.txns
    }

    /// Debits minus credits. An account that was never posted is 0.
    pub fn balance(&self, account: &str) -> i128 {
        self.balances.get(account).copied().unwrap_or(0)
    }

    /// Every account that has been posted, sorted by name, including zeroes.
    pub fn accounts(&self) -> Vec<(String, i128)> {
        self.balances.iter().map(|(k, v)| (k.clone(), *v)).collect()
    }

    /// Return the account's transaction history in journal order.
    ///
    /// Multiple postings to the same account within one transaction are netted
    /// into a single entry. The running balance is the balance immediately
    /// after that transaction. An account with no postings returns an empty
    /// vector.
    pub fn statement(&self, account: &str) -> Result<Vec<AccountEntry>, Error> {
        let mut balance = 0i128;
        let mut entries = Vec::new();
        let Some(indices) = self.by_account.get(account) else {
            return Ok(entries);
        };
        for &index in indices {
            let txn = self.txns.get(index).ok_or(Error::Corrupt)?;
            let mut delta = 0i128;
            for posting in txn.postings.iter().filter(|p| p.account == account) {
                let movement = match posting.side {
                    Side::Debit => posting.amount as i128,
                    Side::Credit => -(posting.amount as i128),
                };
                delta = delta.checked_add(movement).ok_or(Error::Overflow)?;
            }
            balance = balance.checked_add(delta).ok_or(Error::Overflow)?;
            entries.push(AccountEntry {
                txn_id: txn.id,
                key: txn.key.clone(),
                memo: txn.memo.clone(),
                delta,
                balance,
            });
        }
        Ok(entries)
    }

    /// Wrapping sum of balances. A journal this type wrote sums to 0.
    pub fn trial(&self) -> i128 {
        self.balances
            .values()
            .fold(0i128, |a, b| a.wrapping_add(*b))
    }

    /// Get a transaction by its 1-based id.
    pub fn get(&self, id: u64) -> Option<&Txn> {
        if id == 0 {
            return None;
        }
        usize::try_from(id - 1)
            .ok()
            .and_then(|index| self.txns.get(index))
    }

    /// Look up a transaction by idempotency key.
    pub fn find_by_key(&self, key: &str) -> Option<&Txn> {
        self.by_key.get(key).and_then(|&id| self.get(id))
    }

    /// Convenience: transfer `amount` minor units from `from` to `to`.
    /// Creates a two-leg balanced transaction.
    pub fn transfer(
        &mut self,
        key: &str,
        memo: &str,
        from: &str,
        to: &str,
        amount: u64,
    ) -> Result<u64, Error> {
        if amount == 0 {
            return Err(Error::ZeroAmount);
        }
        let postings = [
            Posting {
                account: from.to_string(),
                side: Side::Credit,
                amount,
            },
            Posting {
                account: to.to_string(),
                side: Side::Debit,
                amount,
            },
        ];
        self.post(key, memo, &postings)
    }

    /// Number of distinct accounts that have ever been posted.
    pub fn account_count(&self) -> usize {
        self.balances.len()
    }

    /// Force the underlying file to durable storage.
    pub fn sync(&mut self) -> Result<(), Error> {
        if self.poisoned {
            return Err(Error::Poisoned);
        }
        if let Err(error) = self.file.sync_data() {
            // A failed durability barrier leaves the caller unable to know
            // whether prior writes reached stable storage. Require a reopen
            // and replay before accepting any further mutation.
            self.poisoned = true;
            return Err(Error::Io(error));
        }
        Ok(())
    }

    /// Append a balanced transaction.
    ///
    /// `key` is the caller's idempotency key. The same key and the same body
    /// return the original id and write nothing. The same key with a different
    /// body is [`Error::IdempotencyConflict`].
    pub fn post(&mut self, key: &str, memo: &str, postings: &[Posting]) -> Result<u64, Error> {
        if self.poisoned {
            return Err(Error::Poisoned);
        }
        check_key(key)?;
        check_memo(memo)?;
        check_postings(postings)?;
        if let Some(&id) = self.by_key.get(key) {
            let old = &self.txns[(id - 1) as usize];
            if old.memo == memo && old.postings == postings {
                return Ok(id);
            }
            return Err(Error::IdempotencyConflict { id });
        }
        // Validate and stage only the accounts touched by this transaction.
        // Cloning the full balance index here made every post O(total accounts).
        let updates = prepare_updates(&self.balances, postings)?;
        // Validate the next durable transaction ID before appending anything.
        // A post-write overflow would leave a committed record that this handle
        // could not represent in its in-memory indexes.
        let id = next_txn_id(self.txns.len())?;

        let payload = encode(key, memo, postings);
        let mut rec = Vec::with_capacity(8 + payload.len());
        rec.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        rec.extend_from_slice(&payload);
        rec.extend_from_slice(&crc32(&payload).to_le_bytes());

        let end_before = self.file.stream_position()?;
        if let Err(e) = self
            .file
            .write_all(&rec)
            .and_then(|_| self.file.sync_data())
        {
            // A failed write/sync may leave a partial or uncertain record.
            // Roll back and durably sync the truncation before allowing reuse.
            let rollback = self
                .file
                .set_len(end_before)
                .and_then(|_| self.file.sync_data())
                .and_then(|_| self.file.seek(SeekFrom::Start(end_before)).map(|_| ()));
            if rollback.is_err() {
                self.poisoned = true;
            }
            return Err(Error::Io(e));
        }

        self.by_key.insert(key.to_string(), id);
        self.txns.push(Txn {
            id,
            key: key.to_string(),
            memo: memo.to_string(),
            postings: postings.to_vec(),
        });
        for (account, balance) in updates {
            self.balances.insert(account, balance);
        }
        let txn_index = self.txns.len() - 1;
        let touched_accounts = postings
            .iter()
            .map(|posting| posting.account.as_str())
            .collect::<BTreeSet<_>>();
        for account in touched_accounts {
            self.by_account
                .entry(account.to_string())
                .or_default()
                .push(txn_index);
        }
        Ok(id)
    }
}

fn next_txn_id(current_len: usize) -> Result<u64, Error> {
    u64::try_from(current_len)
        .ok()
        .and_then(|count| count.checked_add(1))
        .ok_or(Error::Overflow)
}

struct Parsed {
    txns: Vec<Txn>,
    balances: BTreeMap<String, i128>,
    by_key: BTreeMap<String, u64>,
    by_account: BTreeMap<String, Vec<usize>>,
    consumed: u64,
}

fn parse_file(file: &mut File, file_len: u64) -> Result<Parsed, Error> {
    if file_len < MAGIC.len() as u64 {
        return Err(Error::Corrupt);
    }

    file.seek(SeekFrom::Start(0))?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic)?;
    if &magic != MAGIC {
        return Err(Error::Corrupt);
    }

    let mut offset = MAGIC.len() as u64;
    let mut txns = Vec::new();
    let mut balances = BTreeMap::new();
    let mut by_key = BTreeMap::new();
    let mut by_account = BTreeMap::<String, Vec<usize>>::new();

    while offset < file_len {
        let remaining = file_len - offset;
        if remaining < 4 {
            break;
        }

        let mut length_bytes = [0u8; 4];
        file.read_exact(&mut length_bytes)?;
        let payload_len = u32::from_le_bytes(length_bytes) as usize;

        // A complete but out-of-range length is corruption, not a torn tail.
        if payload_len == 0 || payload_len > MAX_RECORD {
            return Err(Error::Corrupt);
        }

        let record_len = 4u64
            .checked_add(payload_len as u64)
            .and_then(|length| length.checked_add(4))
            .ok_or(Error::Corrupt)?;
        if record_len > remaining {
            break;
        }

        let mut payload = Vec::new();
        payload.try_reserve_exact(payload_len).map_err(|_| {
            Error::Io(std::io::Error::new(
                std::io::ErrorKind::OutOfMemory,
                "unable to allocate journal record",
            ))
        })?;
        payload.resize(payload_len, 0);
        file.read_exact(&mut payload)?;

        let mut checksum = [0u8; 4];
        file.read_exact(&mut checksum)?;
        if crc32(&payload) != u32::from_le_bytes(checksum) {
            return Err(Error::Corrupt);
        }

        let (key, memo, postings) = decode(&payload)?;
        if by_key.contains_key(&key) {
            return Err(Error::Corrupt);
        }
        apply_in_place(&mut balances, &postings).map_err(|_| Error::Corrupt)?;

        let id = next_txn_id(txns.len()).map_err(|_| Error::Corrupt)?;
        by_key.insert(key.clone(), id);

        let txn_index = txns.len();
        let touched_accounts = postings
            .iter()
            .map(|posting| posting.account.as_str())
            .collect::<BTreeSet<_>>();
        for account in touched_accounts {
            by_account
                .entry(account.to_string())
                .or_default()
                .push(txn_index);
        }

        txns.push(Txn {
            id,
            key,
            memo,
            postings,
        });
        offset = offset.checked_add(record_len).ok_or(Error::Corrupt)?;
    }

    Ok(Parsed {
        txns,
        balances,
        by_key,
        by_account,
        consumed: offset,
    })
}

fn prepare_updates(
    balances: &BTreeMap<String, i128>,
    postings: &[Posting],
) -> Result<Vec<(String, i128)>, Error> {
    // Aggregate net movement first: a balanced transaction must not depend
    // on the order of debit/credit postings for the same account.
    let mut deltas = BTreeMap::<&str, i128>::new();
    for posting in postings {
        let delta = match posting.side {
            Side::Debit => posting.amount as i128,
            Side::Credit => -(posting.amount as i128),
        };
        let entry = deltas.entry(&posting.account).or_insert(0);
        *entry = entry.checked_add(delta).ok_or(Error::Overflow)?;
    }

    // Validate every touched account before any durable or in-memory mutation.
    // The returned plan is bounded by the number of distinct postings, not the
    // total number of accounts already present in the journal.
    let mut updates = Vec::with_capacity(deltas.len());
    for (account, delta) in deltas {
        let current = balances.get(account).copied().unwrap_or(0);
        let next = current.checked_add(delta).ok_or(Error::Overflow)?;
        updates.push((account.to_string(), next));
    }
    Ok(updates)
}

fn apply_in_place(
    balances: &mut BTreeMap<String, i128>,
    postings: &[Posting],
) -> Result<(), Error> {
    let updates = prepare_updates(balances, postings)?;
    for (account, balance) in updates {
        balances.insert(account, balance);
    }
    Ok(())
}

fn check_postings(postings: &[Posting]) -> Result<(), Error> {
    if postings.is_empty() {
        return Err(Error::NoPostings);
    }
    if postings.len() > MAX_POSTINGS {
        return Err(Error::TooManyPostings);
    }
    let mut debit = 0u128;
    let mut credit = 0u128;
    for p in postings {
        if p.amount == 0 {
            return Err(Error::ZeroAmount);
        }
        if !valid_token(&p.account, MAX_ACCOUNT) {
            return Err(Error::BadAccount);
        }
        match p.side {
            Side::Debit => debit = debit.checked_add(p.amount as u128).ok_or(Error::Overflow)?,
            Side::Credit => {
                credit = credit
                    .checked_add(p.amount as u128)
                    .ok_or(Error::Overflow)?
            }
        }
    }
    if debit != credit {
        return Err(Error::Unbalanced { debit, credit });
    }
    Ok(())
}

fn check_key(key: &str) -> Result<(), Error> {
    if key.is_empty() {
        return Err(Error::EmptyKey);
    }
    if key.len() > MAX_KEY {
        return Err(Error::KeyTooLong);
    }
    if !valid_token(key, MAX_KEY) {
        return Err(Error::BadKey);
    }
    Ok(())
}

fn check_memo(memo: &str) -> Result<(), Error> {
    if memo.len() > MAX_MEMO {
        return Err(Error::MemoTooLong);
    }
    if !memo.is_empty() && !printable(memo) {
        return Err(Error::BadMemo);
    }
    Ok(())
}

fn valid_token(s: &str, max: usize) -> bool {
    let n = s.len();
    if n == 0 || n > max || s.starts_with(' ') || s.ends_with(' ') {
        return false;
    }
    printable(s)
}

fn printable(s: &str) -> bool {
    s.chars().all(|character| !character.is_control())
}

fn encode(key: &str, memo: &str, postings: &[Posting]) -> Vec<u8> {
    let mut buf = Vec::new();
    push_str(&mut buf, key);
    push_str(&mut buf, memo);
    buf.extend_from_slice(&(postings.len() as u16).to_le_bytes());
    for p in postings {
        push_str(&mut buf, &p.account);
        buf.push(match p.side {
            Side::Debit => 1,
            Side::Credit => 2,
        });
        buf.extend_from_slice(&p.amount.to_le_bytes());
    }
    buf
}

fn push_str(buf: &mut Vec<u8>, s: &str) {
    buf.extend_from_slice(&(s.len() as u16).to_le_bytes());
    buf.extend_from_slice(s.as_bytes());
}

fn decode(payload: &[u8]) -> Result<(String, String, Vec<Posting>), Error> {
    let mut c = Cur { b: payload, i: 0 };
    let key = c.str()?;
    let memo = c.str()?;
    if !valid_token(&key, MAX_KEY)
        || memo.len() > MAX_MEMO
        || (!memo.is_empty() && !printable(&memo))
    {
        return Err(Error::Corrupt);
    }
    let n = c.u16()? as usize;
    if n == 0 || n > MAX_POSTINGS {
        return Err(Error::Corrupt);
    }
    let mut postings = Vec::with_capacity(n);
    for _ in 0..n {
        let account = c.str()?;
        let side = match c.u8()? {
            1 => Side::Debit,
            2 => Side::Credit,
            _ => return Err(Error::Corrupt),
        };
        let amount = c.u64()?;
        if amount == 0 || !valid_token(&account, MAX_ACCOUNT) {
            return Err(Error::Corrupt);
        }
        postings.push(Posting {
            account,
            side,
            amount,
        });
    }
    if c.i != c.b.len() || check_postings(&postings).is_err() {
        return Err(Error::Corrupt);
    }
    Ok((key, memo, postings))
}

struct Cur<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Cur<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        if self.b.len() - self.i < n {
            return Err(Error::Corrupt);
        }
        let s = &self.b[self.i..self.i + n];
        self.i += n;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, Error> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes(b.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, Error> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes(b.try_into().unwrap()))
    }
    fn str(&mut self) -> Result<String, Error> {
        let n = self.u16()? as usize;
        let b = self.take(n)?;
        let s = std::str::from_utf8(b).map_err(|_| Error::Corrupt)?;
        Ok(s.to_string())
    }
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xffff_ffffu32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            let mask = (c & 1).wrapping_neg();
            c = (c >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !c
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn path(name: &str) -> PathBuf {
        let n = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let mut p = std::env::temp_dir();
        p.push(format!("folio-{name}-{}-{n}", std::process::id()));
        p
    }

    #[test]
    fn transaction_ids_are_checked_before_the_append_boundary() {
        assert_eq!(next_txn_id(0).unwrap(), 1);
        assert_eq!(next_txn_id(41).unwrap(), 42);
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn transaction_id_overflow_is_reported() {
        assert!(matches!(next_txn_id(usize::MAX), Err(Error::Overflow)));
    }

    fn xfer(amount: u64, from: &str, to: &str) -> Vec<Posting> {
        vec![
            Posting {
                account: to.into(),
                side: Side::Debit,
                amount,
            },
            Posting {
                account: from.into(),
                side: Side::Credit,
                amount,
            },
        ]
    }

    #[cfg(unix)]
    #[test]
    fn newly_created_journal_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let p = path("private-permissions");
        let journal = Journal::open(&p).unwrap();
        let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        drop(journal);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn sync_rejects_a_poisoned_handle() {
        let p = path("poisoned-sync");
        let mut journal = Journal::open(&p).unwrap();
        journal.poisoned = true;
        assert!(matches!(journal.sync(), Err(Error::Poisoned)));
        drop(journal);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn same_account_netting_is_order_independent_at_balance_limits() {
        let mut balances = BTreeMap::from([("cash".to_string(), i128::MAX)]);
        let postings = [
            Posting {
                account: "cash".into(),
                side: Side::Debit,
                amount: u64::MAX,
            },
            Posting {
                account: "cash".into(),
                side: Side::Credit,
                amount: u64::MAX,
            },
        ];
        apply_in_place(&mut balances, &postings).unwrap();
        assert_eq!(balances["cash"], i128::MAX);

        let mut balances = BTreeMap::from([("cash".to_string(), i128::MAX)]);
        let postings = [
            Posting {
                account: "cash".into(),
                side: Side::Debit,
                amount: 1,
            },
            Posting {
                account: "fees".into(),
                side: Side::Credit,
                amount: 1,
            },
        ];
        assert!(matches!(
            apply_in_place(&mut balances, &postings),
            Err(Error::Overflow)
        ));
        assert_eq!(balances, BTreeMap::from([("cash".to_string(), i128::MAX)]));
    }

    #[test]
    fn crc_known_vector() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    #[test]
    fn transfer_roundtrip() {
        let p = path("round");
        let mut j = Journal::open(&p).unwrap();
        let id = j.post("k1", "rent", &xfer(1500, "cash", "rent")).unwrap();
        assert_eq!(id, 1);
        assert_eq!(j.balance("rent"), 1500);
        assert_eq!(j.balance("cash"), -1500);
        assert_eq!(j.balance("missing"), 0);
        assert_eq!(j.trial(), 0);
        assert_eq!(j.len(), 1);
        assert!(j.get(u64::MAX).is_none());
        drop(j);
        let j = Journal::open(&p).unwrap();
        assert_eq!(j.len(), 1);
        assert_eq!(j.txns()[0].memo, "rent");
        assert_eq!(j.balance("rent"), 1500);
        assert_eq!(j.balance("cash"), -1500);
        assert_eq!(j.trial(), 0);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn unbalanced_does_not_write() {
        let p = path("unbal");
        let mut j = Journal::open(&p).unwrap();
        let before = std::fs::metadata(&p).unwrap().len();
        let err = j
            .post(
                "k",
                "",
                &[
                    Posting {
                        account: "a".into(),
                        side: Side::Debit,
                        amount: 5,
                    },
                    Posting {
                        account: "b".into(),
                        side: Side::Credit,
                        amount: 4,
                    },
                ],
            )
            .unwrap_err();
        assert!(matches!(
            err,
            Error::Unbalanced {
                debit: 5,
                credit: 4
            }
        ));
        assert_eq!(std::fs::metadata(&p).unwrap().len(), before);
        assert!(j.is_empty());
        drop(j);
        let j = Journal::open(&p).unwrap();
        assert!(j.is_empty());
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn idempotent_and_conflict() {
        let p = path("idem");
        let mut j = Journal::open(&p).unwrap();
        let body = xfer(10, "cash", "fees");
        let id = j.post("same", "m", &body).unwrap();
        let len = std::fs::metadata(&p).unwrap().len();
        assert_eq!(j.post("same", "m", &body).unwrap(), id);
        assert_eq!(std::fs::metadata(&p).unwrap().len(), len);
        assert_eq!(j.len(), 1);
        let err = j.post("same", "other", &body).unwrap_err();
        assert!(matches!(err, Error::IdempotencyConflict { id: 1 }));
        assert_eq!(j.len(), 1);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn rejects_bad_input() {
        let p = path("bad");
        let mut j = Journal::open(&p).unwrap();
        assert!(matches!(
            j.post("", "", &xfer(1, "a", "b")).unwrap_err(),
            Error::EmptyKey
        ));
        assert!(matches!(
            j.post("k", "", &[]).unwrap_err(),
            Error::NoPostings
        ));
        assert!(matches!(
            j.post(
                "k",
                "",
                &[Posting {
                    account: "a".into(),
                    side: Side::Debit,
                    amount: 0
                }]
            )
            .unwrap_err(),
            Error::ZeroAmount
        ));
        assert!(matches!(
            j.post("k", "", &xfer(1, " a", "b")).unwrap_err(),
            Error::BadAccount
        ));
        assert!(matches!(
            j.post("k", "", &xfer(1, "a ", "b")).unwrap_err(),
            Error::BadAccount
        ));
        assert!(matches!(
            j.post("k", "line\n", &xfer(1, "a", "b")).unwrap_err(),
            Error::BadMemo
        ));
        assert!(matches!(
            j.post(&"k".repeat(129), "", &xfer(1, "a", "b"))
                .unwrap_err(),
            Error::KeyTooLong
        ));
        assert!(j.is_empty());
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn split_and_same_account() {
        let p = path("split");
        let mut j = Journal::open(&p).unwrap();
        j.post(
            "s",
            "",
            &[
                Posting {
                    account: "cash".into(),
                    side: Side::Debit,
                    amount: 3,
                },
                Posting {
                    account: "cash".into(),
                    side: Side::Debit,
                    amount: 2,
                },
                Posting {
                    account: "income".into(),
                    side: Side::Credit,
                    amount: 5,
                },
            ],
        )
        .unwrap();
        assert_eq!(j.balance("cash"), 5);
        assert_eq!(j.balance("income"), -5);
        assert_eq!(j.trial(), 0);
        j.post("max", "", &xfer(u64::MAX, "a", "b")).unwrap();
        assert_eq!(j.balance("b"), u64::MAX as i128);
        assert_eq!(j.balance("a"), -(u64::MAX as i128));
        assert_eq!(j.trial(), 0);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn reopen_drops_a_partial_length_header_without_touching_committed_records() {
        let p = path("partial-header");
        let mut journal = Journal::open(&p).unwrap();
        journal
            .post("committed", "kept", &xfer(17, "cash", "fees"))
            .unwrap();
        drop(journal);

        let committed_len = std::fs::metadata(&p).unwrap().len();
        {
            let mut file = OpenOptions::new().append(true).open(&p).unwrap();
            file.write_all(&[0x12, 0x34]).unwrap();
            file.sync_data().unwrap();
        }

        let reopened = Journal::open(&p).unwrap();
        assert_eq!(reopened.len(), 1);
        assert_eq!(reopened.balance("fees"), 17);
        assert_eq!(std::fs::metadata(&p).unwrap().len(), committed_len);
        drop(reopened);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn torn_tail_is_dropped_bad_crc_is_not() {
        let p = path("torn");
        let mut j = Journal::open(&p).unwrap();
        j.post("k", "m", &xfer(9, "cash", "fees")).unwrap();
        drop(j);
        let good = std::fs::metadata(&p).unwrap().len();
        {
            let mut f = OpenOptions::new().append(true).open(&p).unwrap();
            f.write_all(&[5, 0, 0, 0, 1, 2, 3]).unwrap();
        }
        let j = Journal::open(&p).unwrap();
        assert_eq!(j.len(), 1);
        assert_eq!(j.balance("fees"), 9);
        assert_eq!(std::fs::metadata(&p).unwrap().len(), good);
        drop(j);

        let mut bytes = std::fs::read(&p).unwrap();
        bytes[8] ^= 0xff;
        std::fs::write(&p, &bytes).unwrap();
        match Journal::open(&p) {
            Err(Error::Corrupt) => {}
            Err(e) => panic!("{e}"),
            Ok(_) => panic!("opened a corrupt journal"),
        }
        assert_eq!(std::fs::metadata(&p).unwrap().len(), good);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn statement_nets_same_transaction_postings_and_tracks_running_balance() {
        let p = path("statement");
        let mut journal = Journal::open(&p).unwrap();
        journal
            .post(
                "opening",
                "opening balance",
                &[
                    Posting {
                        account: "cash".into(),
                        side: Side::Debit,
                        amount: 100,
                    },
                    Posting {
                        account: "cash".into(),
                        side: Side::Debit,
                        amount: 25,
                    },
                    Posting {
                        account: "equity".into(),
                        side: Side::Credit,
                        amount: 125,
                    },
                ],
            )
            .unwrap();
        journal
            .transfer("vendor", "vendor payment", "cash", "expense", 40)
            .unwrap();
        journal
            .transfer("refund", "refund", "expense", "cash", 10)
            .unwrap();
        journal
            .post(
                "reclass",
                "cash reclassification",
                &[
                    Posting {
                        account: "cash".into(),
                        side: Side::Debit,
                        amount: 7,
                    },
                    Posting {
                        account: "cash".into(),
                        side: Side::Credit,
                        amount: 7,
                    },
                    Posting {
                        account: "equity".into(),
                        side: Side::Debit,
                        amount: 3,
                    },
                    Posting {
                        account: "equity".into(),
                        side: Side::Credit,
                        amount: 3,
                    },
                ],
            )
            .unwrap();

        let statement = journal.statement("cash").unwrap();
        assert_eq!(statement.len(), 4);
        assert_eq!((statement[0].delta, statement[0].balance), (125, 125));
        assert_eq!((statement[1].delta, statement[1].balance), (-40, 85));
        assert_eq!((statement[2].delta, statement[2].balance), (10, 95));
        assert_eq!((statement[3].delta, statement[3].balance), (0, 95));
        assert_eq!(statement[0].key, "opening");
        assert!(journal.statement("not-posted").unwrap().is_empty());

        drop(journal);
        let reopened = Journal::open(&p).unwrap();
        assert_eq!(reopened.statement("cash").unwrap(), statement);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn many_transfers_conserve() {
        let p = path("many");
        let mut j = Journal::open(&p).unwrap();
        let mut rng = 0x1234_5678u64;
        let mut n = 0u32;
        while n < 400 {
            rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
            let from = rng % 20;
            rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
            let to = rng % 20;
            if from == to {
                continue;
            }
            rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
            let amt = (rng % 500) + 1;
            j.post(
                &format!("k{n}"),
                "",
                &xfer(amt, &format!("a{from}"), &format!("a{to}")),
            )
            .unwrap();
            n += 1;
        }
        assert_eq!(j.trial(), 0);
        assert_eq!(j.len(), 400);
        let accounts = j.accounts();
        drop(j);
        let j = Journal::open(&p).unwrap();
        assert_eq!(j.len(), 400);
        assert_eq!(j.trial(), 0);
        assert_eq!(j.accounts(), accounts);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn impossible_record_length_is_corruption_not_a_torn_tail() {
        let p = path("bad-length");
        let mut journal = Journal::open(&p).unwrap();
        journal.post("k", "", &xfer(1, "cash", "fees")).unwrap();
        drop(journal);

        let mut file = OpenOptions::new().append(true).open(&p).unwrap();
        file.write_all(&((MAX_RECORD as u32) + 1).to_le_bytes())
            .unwrap();
        file.sync_all().unwrap();
        let damaged_len = std::fs::metadata(&p).unwrap().len();

        assert!(matches!(Journal::open(&p), Err(Error::Corrupt)));
        assert_eq!(std::fs::metadata(&p).unwrap().len(), damaged_len);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn unicode_control_characters_are_rejected() {
        let p = path("unicode-control");
        let mut journal = Journal::open(&p).unwrap();
        assert!(matches!(
            journal.post("k", "note\u{0085}", &xfer(1, "cash", "fees")),
            Err(Error::BadMemo)
        ));
        assert!(matches!(
            journal.post("k", "", &xfer(1, "cash\u{0085}", "fees")),
            Err(Error::BadAccount)
        ));
        assert_eq!(journal.len(), 0);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn bad_magic() {
        let p = path("magic");
        std::fs::write(&p, b"nope").unwrap();
        match Journal::open(&p) {
            Err(Error::Corrupt) => {}
            Err(e) => panic!("{e}"),
            Ok(_) => panic!("opened a corrupt journal"),
        }
        let _ = std::fs::remove_file(&p);
    }
}
