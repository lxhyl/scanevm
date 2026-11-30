//! `scanevm tx`: the contracts a transaction ran, in call order, each with its
//! proxy resolution and verified source (fetched as `source` does).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::Args;
use colored::Colorize;
use serde::Serialize;

use crate::chains::{resolve_chain, ChainInfo};
use crate::commands::contract::{etherscan_client, flatten_files, write_file};
use crate::config::{Config, OutputFormat};
use crate::error::{Result, ScanevmError};
use crate::fetch::{disk_paths, report_json, Fetcher, Report, ReportJson, Status};
use crate::output::{print_json, print_table};
use crate::proxy::{resolve_given, resolve_json, Kind, Resolution, ResolveJson};
use crate::rpc::{hex_to_u64, host, Reader};
use crate::sources::lang_ext;
use crate::trace::TraceContract;
use crate::tx::{trace_tx, TxTrace};
use crate::util::{checksum, run_limited, sanitize_rel_path};

/// Contracts looked up at once (as `facets` does).
const CONCURRENCY: usize = 4;

#[derive(Debug, Args)]
pub struct TxArgs {
    /// Transaction hash (0x followed by 64 hex chars)
    #[arg(value_parser = crate::commands::parse_tx_hash)]
    hash: String,
    /// Chain name or ID (e.g. ethereum, polygon, base, 137)
    #[arg(long, short = 'c')]
    chain: String,
    /// Your own RPC for this chain: asked first for the trace
    /// (debug_traceTransaction or trace_transaction) and for chain reads.
    /// Only its host is ever printed.
    #[arg(long, value_name = "URL")]
    rpc: Option<String>,
    /// Download every verified contract's source into this directory, one
    /// subdirectory per contract, numbered in call order (01-<Name>, …)
    #[arg(long)]
    save: Option<PathBuf>,
    /// Concatenate each contract's files: with --save, one <NN>-<Name>.flat.sol
    /// per contract; without, every contract to stdout
    #[arg(long)]
    flatten: bool,
    /// Output as JSON (ignored with --flatten alone)
    #[arg(long)]
    json: bool,
}

/// One row: a contract the transaction ran, looked up.
struct Entry {
    contract: TraceContract,
    /// For code that ran without a frame of its own (see [`look_up`]): the row
    /// of the proxy it runs behind.
    impl_of: Option<usize>,
    report: Report,
    /// `None`: not checked (no code, or an implementation row).
    resolution: Option<Result<Resolution>>,
}

pub async fn run(args: &TxArgs, cfg: &Config) -> Result<()> {
    let chain = resolve_chain(&args.chain)?;
    let rpc = args.rpc.as_deref().map(check_rpc_url).transpose()?;
    let es = etherscan_client(cfg, &chain);
    let reader = Reader::new(chain, es.as_ref(), cfg.no_cache).with_rpc(rpc);
    let fetcher = Fetcher::new(chain, &reader, es.as_ref(), cfg.no_cache);
    if let Some(url) = rpc {
        check_rpc_chain(&reader, url, &chain).await?;
    }

    let trace = trace_tx(&reader, &chain, &args.hash, rpc, cfg.no_cache).await?;
    let entries = look_up(&reader, &fetcher, &trace).await;

    if args.flatten && args.save.is_none() {
        print_flat(&entries);
        print_summary(&trace, &entries, &chain);
        return Ok(());
    }
    if args.json || cfg.default_output == OutputFormat::Json {
        print_json(&tx_json(&trace, &entries, &chain));
    } else {
        print_table(rows(&entries));
        print_summary(&trace, &entries, &chain);
    }
    if let Some(dir) = &args.save {
        save_sources(&entries, dir, args.flatten)?;
    }
    Ok(())
}

/// `--rpc` must be an http(s) URL. The URL itself is never echoed: it may
/// carry a key.
fn check_rpc_url(url: &str) -> Result<&str> {
    let u = url.trim();
    if u.starts_with("https://") || u.starts_with("http://") {
        Ok(u)
    } else {
        Err(ScanevmError::BadInput(
            "--rpc must be an http:// or https:// URL".to_string(),
        ))
    }
}

/// Refuse an `--rpc` for another chain: its trace would be of the wrong
/// transaction, or none. An RPC that can't be reached is left to fail later,
/// with the other sources still asked.
async fn check_rpc_chain(reader: &Reader<'_>, url: &str, chain: &ChainInfo) -> Result<()> {
    let id = match reader
        .call_at(
            url,
            "eth_chainId",
            serde_json::json!([]),
            Duration::from_secs(20),
        )
        .await
    {
        Ok(v) => v.as_str().map(hex_to_u64),
        Err(_) => None,
    };
    match id {
        Some(id) if id != chain.chain_id => Err(ScanevmError::BadInput(format!(
            "--rpc ({}) serves chain {id}, not {}",
            host(url),
            chain.label()
        ))),
        _ => Ok(()),
    }
}

/// Fetch each contract's source and resolve it as a proxy, then add the code
/// that ran without a frame of its own: an EIP-7702 account's delegate, and,
/// without a trace (receipt only), the implementation behind each proxy,
/// resolved at the latest block. A diamond's facets aren't added: a trace
/// lists the ones that ran.
async fn look_up(reader: &Reader<'_>, fetcher: &Fetcher<'_>, trace: &TxTrace) -> Vec<Entry> {
    let checked = run_limited(trace.contracts.clone(), CONCURRENCY, |c| async move {
        let report = fetcher.fetch(&c.address).await;
        let has_code = report.code.as_ref().is_none_or(|code| code.size > 0);
        let resolution = if has_code {
            Some(resolve_given(reader, report.source.as_ref(), &c.address).await)
        } else {
            None
        };
        Entry {
            contract: c,
            impl_of: None,
            report,
            resolution,
        }
    })
    .await;

    let listed: HashSet<&str> = checked
        .iter()
        .map(|e| e.contract.address.as_str())
        .collect();
    let mut wanted: Vec<(usize, TraceContract)> = Vec::new();
    for (i, e) in checked.iter().enumerate() {
        let Some(Ok(r)) = &e.resolution else {
            continue;
        };
        if r.is_multi_facet() || !(trace.incomplete || r.kind == Kind::Eip7702) {
            continue;
        }
        let Some(imp) = r.implementation.as_deref().map(str::to_ascii_lowercase) else {
            continue;
        };
        if listed.contains(imp.as_str()) || wanted.iter().any(|(_, c)| c.address == imp) {
            continue;
        }
        wanted.push((
            i,
            TraceContract {
                address: imp,
                depth: e.contract.depth + 1,
                kinds: vec!["implementation".to_string()],
            },
        ));
    }
    let addrs: Vec<String> = wanted.iter().map(|(_, c)| c.address.clone()).collect();
    let reports = run_limited(
        addrs,
        CONCURRENCY,
        |a| async move { fetcher.fetch(&a).await },
    )
    .await;

    // Each added row goes right after its proxy.
    let mut out: Vec<Entry> = Vec::with_capacity(checked.len() + wanted.len());
    let mut added = wanted.into_iter().zip(reports).peekable();
    for (i, e) in checked.into_iter().enumerate() {
        out.push(e);
        let proxy_row = out.len() - 1;
        while added.peek().is_some_and(|((j, _), _)| *j == i) {
            let ((_, contract), report) = added.next().expect("peeked");
            out.push(Entry {
                contract,
                impl_of: Some(proxy_row),
                report,
                resolution: None,
            });
        }
    }
    out
}

/// The scan core's name for a proxy kind (`eip1967`, `diamond`, …).
fn kind_name(k: Kind) -> String {
    serde_json::to_value(k)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn name_of(e: &Entry) -> String {
    match (&e.report.source, e.report.status) {
        (Some(s), _) if !s.fetched.name.is_empty() => s.fetched.name.clone(),
        (Some(_), _) => "?".to_string(),
        (None, Status::NoCode) => {
            match e.report.code.as_ref().and_then(|c| c.delegation.as_ref()) {
                Some(_) => "(EIP-7702 account)".to_string(),
                None => "(no code)".to_string(),
            }
        }
        (None, _) => "—".to_string(),
    }
}

fn source_of(e: &Entry) -> String {
    match (&e.report.source, e.report.status) {
        (Some(s), _) => format!(
            "{} ({})",
            s.fetched.provider.as_str(),
            s.fetched.quality.as_str()
        ),
        (None, Status::NotVerified) => "not verified".to_string(),
        (None, Status::NoCode) => "—".to_string(),
        (None, _) => format!(
            "error: {}",
            e.report
                .error
                .as_ref()
                .map_or("unknown", |x| x.kind.as_str())
        ),
    }
}

fn proxy_of(e: &Entry, row_of: &HashMap<&str, usize>) -> String {
    let r = match &e.resolution {
        None => return String::new(),
        Some(Err(_)) => return "?".to_string(),
        Some(Ok(r)) if r.kind == Kind::None => return String::new(),
        Some(Ok(r)) => r,
    };
    let kind = kind_name(r.kind);
    if let Some(f) = r.facets.as_ref().filter(|_| r.is_multi_facet()) {
        return format!("{kind} ({} facets)", f.facets.len());
    }
    match &r.implementation {
        Some(i) => match row_of.get(i.to_ascii_lowercase().as_str()) {
            Some(j) => format!("{kind} → #{}", j + 1),
            None => format!("{kind} → {i}"),
        },
        None => kind,
    }
}

#[derive(tabled::Tabled)]
struct Row {
    #[tabled(rename = "#")]
    n: usize,
    #[tabled(rename = "Depth")]
    depth: usize,
    #[tabled(rename = "Address")]
    address: String,
    #[tabled(rename = "Name")]
    name: String,
    #[tabled(rename = "Via")]
    via: String,
    #[tabled(rename = "Proxy")]
    proxy: String,
    #[tabled(rename = "Source")]
    source: String,
}

fn rows(entries: &[Entry]) -> Vec<Row> {
    let lower: Vec<String> = entries
        .iter()
        .map(|e| e.contract.address.to_ascii_lowercase())
        .collect();
    let row_of: HashMap<&str, usize> = lower
        .iter()
        .enumerate()
        .map(|(i, a)| (a.as_str(), i))
        .collect();
    entries
        .iter()
        .enumerate()
        .map(|(i, e)| Row {
            n: i + 1,
            depth: e.contract.depth,
            address: checksum(&e.contract.address),
            name: name_of(e),
            via: match e.impl_of {
                Some(p) => format!("impl of #{}", p + 1),
                None => e.contract.kinds.join(", "),
            },
            proxy: proxy_of(e, &row_of),
            source: source_of(e),
        })
        .collect()
}

fn describe_source(t: &TxTrace) -> String {
    let host = t.source_host.as_deref().unwrap_or("?");
    match t.source.as_str() {
        "callTracer" => format!("a debug_traceTransaction (callTracer) trace from {host}"),
        "trace_transaction" => format!("a trace_transaction trace from {host}"),
        "blockscout" => format!("Blockscout's raw trace ({host})"),
        _ => "the receipt only".to_string(),
    }
}

/// What the list is and where it came from, on stderr (stdout stays the table).
fn print_summary(t: &TxTrace, entries: &[Entry], chain: &ChainInfo) {
    let added = entries.iter().filter(|e| e.impl_of.is_some()).count();
    let frames = t
        .frames
        .map(|f| format!(", {f} frames"))
        .unwrap_or_default();
    let tx = match (t.status.as_deref(), t.block) {
        (Some(s), Some(b)) => format!("; tx {s} in block {b}"),
        (Some(s), None) => format!("; tx {s}"),
        (None, Some(b)) => format!("; block {b}"),
        (None, None) => String::new(),
    };
    let extra = if added > 0 {
        format!(" (+{added} implementation(s) that ran behind a proxy)")
    } else {
        String::new()
    };
    let order = if t.incomplete {
        "the one called, then event emitters in log order"
    } else {
        "in call order"
    };
    eprintln!(
        "{}",
        format!(
            "{} contracts ({order}){extra}, from {}{frames}{tx}",
            entries.len() - added,
            describe_source(t)
        )
        .dimmed()
    );
    if t.incomplete {
        eprintln!(
            "{}",
            "incomplete: no trace was available, so only the receipt's contracts are listed \
             (the one the tx called and those that emitted events, plus the current \
             implementation behind each proxy). Contracts it called without emitting an event \
             are missing: pass --rpc <URL> of a node that serves debug_traceTransaction or \
             trace_transaction for the full list."
                .yellow()
        );
        for (i, e) in entries.iter().enumerate() {
            if let Some(Ok(r)) = &e.resolution {
                if r.is_multi_facet() {
                    eprintln!(
                        "{}",
                        format!(
                            "#{} is a {}: the receipt can't tell which facets ran — run: \
                             scanevm facets {} -c {}",
                            i + 1,
                            r.kind.label(),
                            checksum(&e.contract.address),
                            chain.name
                        )
                        .yellow()
                    );
                }
            }
        }
    }
    for n in &t.notes {
        eprintln!("{}", format!("note: {n}").dimmed());
    }
}

// ---- --json: the scan core's tx report, each contract with its source report ----

#[derive(Serialize)]
struct TxJson<'a> {
    chain_id: u64,
    chain: &'a str,
    hash: &'a str,
    block: Option<u64>,
    from: Option<String>,
    to: Option<String>,
    status: Option<&'a str>,
    source: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_host: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    incomplete: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    frames: Option<usize>,
    contracts: Vec<ContractJson<'a>>,
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    notes: &'a [String],
}

#[derive(Serialize)]
struct ContractJson<'a> {
    address: String,
    depth: usize,
    kinds: &'a [String],
    /// For an added implementation row: the proxy it runs behind.
    #[serde(skip_serializing_if = "Option::is_none")]
    implementation_of: Option<String>,
    /// The proxy resolution, when the contract is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    resolution: Option<ResolveJson>,
    /// The source report, as `source --json` prints it.
    report: ReportJson<'a>,
}

fn tx_json<'a>(t: &'a TxTrace, entries: &'a [Entry], chain: &'a ChainInfo) -> TxJson<'a> {
    TxJson {
        chain_id: chain.chain_id,
        chain: chain.name,
        hash: &t.hash,
        block: t.block,
        from: t.from.as_deref().map(checksum),
        to: t.to.as_deref().map(checksum),
        status: t.status.as_deref(),
        source: &t.source,
        source_host: t.source_host.as_deref(),
        incomplete: t.incomplete.then_some(true),
        frames: t.frames,
        contracts: entries
            .iter()
            .map(|e| ContractJson {
                address: checksum(&e.contract.address),
                depth: e.contract.depth,
                kinds: &e.contract.kinds,
                implementation_of: e.impl_of.map(|p| checksum(&entries[p].contract.address)),
                resolution: match &e.resolution {
                    Some(Ok(r)) if r.kind != Kind::None => {
                        Some(resolve_json(r, chain, &e.contract.address))
                    }
                    _ => None,
                },
                report: report_json(&e.report),
            })
            .collect(),
        notes: &t.notes,
    }
}

// ---- source on disk / stdout ----

/// `01-<Name>`: the call-order number keeps names apart (a transaction often
/// runs several contracts of the same name) and sorts the directory.
fn label(n: usize, width: usize, name: &str) -> String {
    let name = if name.is_empty() { "Contract" } else { name };
    format!(
        "{n:0width$}-{}",
        sanitize_rel_path(&name.replace(['/', '\\'], "_"))
    )
}

fn save_sources(entries: &[Entry], dir: &Path, flatten: bool) -> Result<()> {
    let width = entries.len().to_string().len().max(2);
    let mut saved = 0usize;
    let mut skipped: Vec<String> = Vec::new();
    for (i, e) in entries.iter().enumerate() {
        let Some(stored) = &e.report.source else {
            skipped.push(format!("#{}", i + 1));
            continue;
        };
        let f = &stored.fetched;
        let label = label(i + 1, width, &f.name);
        if flatten {
            let path = write_file(
                dir,
                &format!("{label}.flat.{}", lang_ext(&f.language)),
                &flatten_files(&f.sources),
            )?;
            eprintln!("Saved: {}", path.display());
        } else {
            let sub = dir.join(&label);
            for ((_, content), rel) in f.sources.iter().zip(disk_paths(f)) {
                write_file(&sub, &rel, content)?;
            }
            let n = f.sources.len();
            let files = if n == 1 { "file" } else { "files" };
            eprintln!("Saved: {} ({n} {files})", sub.display());
        }
        saved += 1;
    }
    eprintln!(
        "{}",
        format!(
            "Saved {saved} of {} contracts to {}",
            entries.len(),
            dir.display()
        )
        .green()
    );
    if !skipped.is_empty() {
        eprintln!(
            "{}",
            format!(
                "note: no verified source for {} (skipped)",
                skipped.join(", ")
            )
            .dimmed()
        );
    }
    Ok(())
}

/// Every verified contract's files to stdout, each under a banner.
fn print_flat(entries: &[Entry]) {
    for (i, e) in entries.iter().enumerate() {
        let Some(stored) = &e.report.source else {
            continue;
        };
        let f = &stored.fetched;
        println!(
            "// ===== #{} {} {} ({} {}) =====\n",
            i + 1,
            if f.name.is_empty() { "?" } else { &f.name },
            checksum(&e.contract.address),
            f.provider.as_str(),
            f.quality.as_str()
        );
        print!("{}", flatten_files(&f.sources));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diamond::{Facet, Facets, Source};

    const PROXY: &str = "0x3c499c542cef5e3811e1192ce70d8cc03d5c3359";
    const IMPL: &str = "0x235ae97b28466db30469b89a9fe4cff0659f82cb";
    const ELSEWHERE: &str = "0x43506849d7c04f9138d1a2050bbf3a0c054402dd";
    const DIAMOND: &str = "0x1231deb6f5749ef6ce6943a275a1d3e7486f4eae";

    fn entry(address: &str, kinds: &[&str], status: Status) -> Entry {
        Entry {
            contract: TraceContract {
                address: address.to_string(),
                depth: 1,
                kinds: kinds.iter().map(|k| k.to_string()).collect(),
            },
            impl_of: None,
            report: Report {
                chain: resolve_chain("polygon").unwrap(),
                address: address.to_string(),
                status,
                code: None,
                source: None,
                attempts: vec![],
                error: None,
            },
            resolution: None,
        }
    }

    fn proxy_to(kind: Kind, implementation: Option<&str>, facets: Option<usize>) -> Resolution {
        Resolution {
            kind,
            variant: None,
            high_confidence: true,
            implementation: implementation.map(checksum),
            beacon: None,
            admin: None,
            facets: facets.map(|n| Facets {
                facets: (0..n)
                    .map(|i| Facet {
                        address: format!("0x{i:040x}"),
                        selectors: vec![],
                    })
                    .collect(),
                source: Source::Loupe,
                truncated: false,
            }),
            hint_from: None,
        }
    }

    #[test]
    fn rows_point_proxies_at_their_implementation() {
        let mut p = entry(PROXY, &["log"], Status::NotVerified);
        p.resolution = Some(Ok(proxy_to(Kind::Zeppelinos, Some(IMPL), None)));
        let mut i = entry(IMPL, &["implementation"], Status::NotVerified);
        i.impl_of = Some(0);
        let mut far = entry(DIAMOND, &["call"], Status::NotVerified);
        far.resolution = Some(Ok(proxy_to(Kind::Eip1967, Some(ELSEWHERE), None)));
        let mut d = entry(DIAMOND, &["call"], Status::NotVerified);
        d.resolution = Some(Ok(proxy_to(Kind::Diamond, None, Some(43))));
        let mut unknown = entry(
            "0x5555555555555555555555555555555555555555",
            &["staticcall"],
            Status::Error,
        );
        unknown.resolution = Some(Err(ScanevmError::Network("x".into())));

        let rows = rows(&[p, i, far, d, unknown]);
        assert_eq!(rows[0].proxy, "zeppelinos → #2");
        assert_eq!(rows[0].address, checksum(PROXY));
        assert_eq!(rows[1].via, "impl of #1");
        assert_eq!(rows[2].proxy, format!("eip1967 → {}", checksum(ELSEWHERE)));
        assert_eq!(rows[3].proxy, "diamond (43 facets)");
        assert_eq!(rows[4].proxy, "?");
        assert_eq!(rows[4].source, "error: unknown");
        assert_eq!(rows[0].source, "not verified");
    }

    #[test]
    fn json_carries_the_cores_tx_fields() {
        let t = TxTrace {
            hash: "0xab".into(),
            block: Some(7),
            from: Some(ELSEWHERE.into()),
            to: Some(PROXY.into()),
            status: Some("success".into()),
            source: "receipt".into(),
            source_host: None,
            incomplete: true,
            frames: None,
            contracts: vec![],
            notes: vec![],
        };
        let mut p = entry(PROXY, &["call"], Status::NotVerified);
        p.resolution = Some(Ok(proxy_to(Kind::Zeppelinos, Some(IMPL), None)));
        let mut i = entry(IMPL, &["implementation"], Status::NotVerified);
        i.impl_of = Some(0);
        let entries = [p, i];
        let chain = resolve_chain("polygon").unwrap();
        let v = serde_json::to_value(tx_json(&t, &entries, &chain)).unwrap();
        assert_eq!(v["incomplete"], true);
        assert_eq!(v["to"], checksum(PROXY));
        assert!(v.get("frames").is_none() && v.get("notes").is_none());
        assert_eq!(v["contracts"][0]["resolution"]["kind"], "zeppelinos");
        assert_eq!(v["contracts"][1]["implementation_of"], checksum(PROXY));
        assert_eq!(v["contracts"][1]["report"]["status"], "not_verified");
    }

    #[test]
    fn rpc_urls_are_checked_without_echoing_them() {
        assert_eq!(
            check_rpc_url(" https://node.example/KEY ").unwrap(),
            "https://node.example/KEY"
        );
        let e = check_rpc_url("node.example/SECRET").unwrap_err();
        assert_eq!(e.exit_code(), 2);
        assert!(!e.to_string().contains("SECRET"));
    }

    #[test]
    fn save_labels_number_in_call_order() {
        assert_eq!(label(3, 2, "UniswapV2Pair"), "03-UniswapV2Pair");
        assert_eq!(label(12, 3, ""), "012-Contract");
        assert_eq!(label(1, 2, "../a/b"), "01-.._a_b");
    }

    #[test]
    fn kind_names_are_the_cores() {
        assert_eq!(kind_name(Kind::Eip1967), "eip1967");
        assert_eq!(kind_name(Kind::Eip1967Beacon), "eip1967-beacon");
        assert_eq!(kind_name(Kind::Diamond), "diamond");
    }
}
