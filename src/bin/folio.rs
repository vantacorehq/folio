use folio::Journal;
use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err((code, message)) => {
            eprintln!("folio: {message}");
            ExitCode::from(code)
        }
    }
}

fn run() -> Result<(), (u8, String)> {
    let mut args = env::args_os().skip(1);
    let path = args.next().map(PathBuf::from).ok_or_else(|| (2, usage()))?;
    let command = args
        .next()
        .and_then(|value| value.into_string().ok())
        .ok_or_else(|| (2, usage()))?;
    let rest = args
        .map(|value| {
            value
                .into_string()
                .map_err(|_| (2, "arguments must be valid UTF-8".into()))
        })
        .collect::<Result<Vec<_>, _>>()?;

    if !matches!(
        command.as_str(),
        "init" | "verify" | "sync" | "accounts" | "balance" | "statement" | "transfer"
    ) {
        return Err((2, usage()));
    }
    if !matches!(command.as_str(), "init" | "transfer") && !path.is_file() {
        return Err((1, format!("journal does not exist: {}", path.display())));
    }

    match command.as_str() {
        "init" if rest.is_empty() => {
            let journal = Journal::open(&path).map_err(fail)?;
            println!("ready {} ({} transactions)", path.display(), journal.len());
        }
        "verify" if rest.is_empty() => {
            let journal = Journal::open(&path).map_err(fail)?;
            if journal.trial() != 0 {
                return Err((1, "journal trial balance is not zero".into()));
            }
            println!(
                "valid transactions={} accounts={} trial=0",
                journal.len(),
                journal.account_count()
            );
        }
        "sync" if rest.is_empty() => {
            let mut journal = Journal::open(&path).map_err(fail)?;
            journal.sync().map_err(fail)?;
            println!("synced transactions={}", journal.len());
        }
        "accounts" if rest.is_empty() => {
            let journal = Journal::open(&path).map_err(fail)?;
            for (account, balance) in journal.accounts() {
                println!("{account}\t{balance}");
            }
        }
        "balance" if rest.len() == 1 => {
            let journal = Journal::open(&path).map_err(fail)?;
            println!("{}", journal.balance(&rest[0]));
        }
        "statement" if rest.len() == 1 => {
            let journal = Journal::open(&path).map_err(fail)?;
            println!("id\tkey\tdelta\tbalance\tmemo");
            for entry in journal.statement(&rest[0]).map_err(fail)? {
                println!(
                    "{}\t{}\t{}\t{}\t{}",
                    entry.txn_id, entry.key, entry.delta, entry.balance, entry.memo
                );
            }
        }
        "transfer" if rest.len() == 5 => {
            let amount = rest[4]
                .parse::<u64>()
                .map_err(|_| (2, "amount must be a positive integer in minor units".into()))?;
            let mut journal = Journal::open(&path).map_err(fail)?;
            let id = journal
                .transfer(&rest[0], &rest[1], &rest[2], &rest[3], amount)
                .map_err(fail)?;
            println!("transaction={id} key={} amount={amount}", rest[0]);
        }
        _ => return Err((2, usage())),
    }
    Ok(())
}

fn fail(error: impl std::fmt::Display) -> (u8, String) {
    (1, error.to_string())
}

fn usage() -> String {
    "usage: folio <journal> <init|verify|sync|accounts|balance ACCOUNT|statement ACCOUNT|transfer KEY MEMO FROM TO MINOR_UNITS>".into()
}
