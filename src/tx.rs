//! Which contracts a transaction ran, in call order (port of the scan core's
//! `/v1/tx`, corejs/src/tx.ts). Only which contracts: no values, arguments or
//! storage.
//!
//! Where the list comes from, first that answers:
//!   1. the user's own RPC (`tx --rpc`), when given: `debug_traceTransaction`
//!      with callTracer, else `trace_transaction`;
//!   2. the chain's Blockscout instance: `/api/v2/transactions/{hash}/raw-trace`;
//!   3. the chain's public RPCs known to trace (see [`trace_sources`]), the
//!      same two methods;
//!   4. the receipt: the contract the transaction called (or created) and
//!      every contract that emitted an event. Such a list is `incomplete`.
//!
//! Sourcify has no transaction API, and most public RPCs don't serve traces,
//! so the chain table only lists the endpoints that were seen to trace.
//! A traced list is cached for good once its block is [`FINAL_DEPTH`] deep, so
//! asking again costs no request. The receipt also gives the block and the
//! status.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::cache::Cache;
use crate::chains::{trace_sources, ChainInfo};
use crate::error::{Result, ScanevmError};
use crate::rpc::{bare, hex_to_u64, host, Reader};
use crate::sources::Http;
use crate::trace::{read_receipt, read_trace, TraceContract, TraceSummary};

/// Blocks a transaction must be buried under before its list is cached for good.
const FINAL_DEPTH: u64 = 64;
/// Tracing a big transaction takes a node a while.
const TRACE_TIMEOUT: Duration = Duration::from_secs(60);

/// The contracts a transaction ran, and where that list came from.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TxTrace {
    pub hash: String,
    pub block: Option<u64>,
    /// Lowercase addresses.
    pub from: Option<String>,
    /// What the transaction called, or the contract it created.
    pub to: Option<String>,
    /// success | reverted
    pub status: Option<String>,
    /// callTracer | trace_transaction | blockscout | receipt
    pub source: String,
    /// The host the trace came from (an RPC or a Blockscout instance).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_host: Option<String>,
    /// No trace: only the receipt's contracts are listed.
    #[serde(default)]
    pub incomplete: bool,
    /// Frames in the trace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frames: Option<usize>,
    /// In the order they first ran.
    pub contracts: Vec<TraceContract>,
    /// What failed on the way (hosts and their errors). Never cached.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

struct Traced {
    summary: TraceSummary,
    source: &'static str,
    host: String,
}

/// The contracts transaction `hash` ran. `rpc` is the user's own RPC; the
/// reader asks it first too.
pub async fn trace_tx(
    reader: &Reader<'_>,
    chain: &ChainInfo,
    hash: &str,
    rpc: Option<&str>,
    no_cache: bool,
) -> Result<TxTrace> {
    let cache = Cache::new(no_cache);
    let key = format!("tx|{}|{hash}", chain.chain_id);
    if let Some(t) = cache
        .get(&key)
        .and_then(|raw| serde_json::from_str::<TxTrace>(&raw).ok())
    {
        return Ok(t);
    }

    let mut notes: Vec<String> = Vec::new();
    // The receipt first: its block and status, and the contracts to fall back
    // on. `Ok(None)`: the RPCs don't know the transaction (another chain, not
    // mined yet, or history they pruned), so the traces are still asked.
    let receipt = reader.receipt(hash).await;
    if let Err(e) = &receipt {
        notes.push(format!("receipt: {}", bare(e)));
    }

    let mut traced = None;
    if let Some(url) = rpc {
        traced = trace_over_rpc(reader, url, hash, chain.chain_id, &mut notes).await;
    }
    let sources = trace_sources(chain);
    if traced.is_none() {
        if let Some(base) = sources.blockscout {
            traced = trace_from_blockscout(base, hash, chain.chain_id, &mut notes).await;
        }
    }
    for url in sources.rpc {
        if traced.is_some() {
            break;
        }
        if Some(*url) != rpc {
            traced = trace_over_rpc(reader, url, hash, chain.chain_id, &mut notes).await;
        }
    }

    let rc = receipt.as_ref().ok().and_then(Option::as_ref);
    let field = |k: &str| rc.and_then(|r| r[k].as_str());
    let addr = |k: &str| {
        field(k)
            .filter(|a| crate::trace::is_address(a))
            .map(str::to_ascii_lowercase)
    };
    let status = match field("status") {
        Some("0x1") => Some("success"),
        Some("0x0") => Some("reverted"),
        _ => traced.as_ref().map(|t| {
            if t.summary.reverted {
                "reverted"
            } else {
                "success"
            }
        }),
    };
    let block = field("blockNumber").map(hex_to_u64);
    let from = addr("from").or_else(|| traced.as_ref().and_then(|t| t.summary.from.clone()));
    let to = addr("to")
        .or_else(|| addr("contractAddress"))
        .or_else(|| traced.as_ref().and_then(|t| t.summary.to.clone()));
    let mut out = TxTrace {
        hash: hash.to_string(),
        block,
        from,
        to,
        status: status.map(str::to_string),
        source: String::new(),
        source_host: None,
        incomplete: false,
        frames: None,
        contracts: Vec::new(),
        notes: Vec::new(),
    };

    if let Some(t) = traced {
        out.source = t.source.to_string();
        out.source_host = Some(t.host);
        out.frames = Some(t.summary.frames);
        out.contracts = t.summary.contracts;
        if let Some(b) = out.block {
            if matches!(reader.block_number().await, Ok(head) if head.saturating_sub(b) >= FINAL_DEPTH)
            {
                if let Ok(raw) = serde_json::to_string(&out) {
                    cache.put(&key, &raw, None);
                }
            }
        }
        out.notes = notes;
        return Ok(out);
    }
    if let Some(rc) = rc {
        out.source = "receipt".to_string();
        out.incomplete = true;
        out.contracts = read_receipt(rc, chain.chain_id);
        out.notes = notes;
        return Ok(out);
    }
    let why = if notes.is_empty() {
        String::new()
    } else {
        format!(": {}", notes.join("; "))
    };
    if matches!(receipt, Ok(None)) {
        return Err(ScanevmError::NotFound(format!(
            "no transaction {hash} on {} (another chain, or not mined yet){why}",
            chain.label()
        )));
    }
    let hint = if rpc.is_none() {
        "; pass --rpc <URL> with an RPC for this chain"
    } else {
        ""
    };
    Err(ScanevmError::Network(format!(
        "{}: no trace or receipt for {hash}{why}{hint}",
        chain.label()
    )))
}

/// `debug_traceTransaction` with callTracer, else `trace_transaction`, on one RPC.
async fn trace_over_rpc(
    reader: &Reader<'_>,
    url: &str,
    hash: &str,
    chain_id: u64,
    notes: &mut Vec<String>,
) -> Option<Traced> {
    let tries = [
        (
            "debug_traceTransaction",
            json!([hash, { "tracer": "callTracer" }]),
            "callTracer",
        ),
        ("trace_transaction", json!([hash]), "trace_transaction"),
    ];
    for (method, params, source) in tries {
        // Free endpoints drop requests at times: ask once more before moving on.
        let mut answer = reader
            .call_at(url, method, params.clone(), TRACE_TIMEOUT)
            .await;
        if answer.as_ref().is_err_and(worth_retrying) {
            answer = reader.call_at(url, method, params, TRACE_TIMEOUT).await;
        }
        match answer {
            Ok(v) => match read_trace(&v, chain_id).filter(|t| t.frames > 0) {
                Some(summary) => {
                    return Some(Traced {
                        summary,
                        source,
                        host: host(url).to_string(),
                    })
                }
                None => notes.push(format!("{}: {method}: no trace in the answer", host(url))),
            },
            Err(e) => {
                notes.push(bare(&e));
                // Unreachable: the other method won't fare better.
                if matches!(e, ScanevmError::Network(_)) {
                    break;
                }
            }
        }
    }
    None
}

/// Transport trouble, or a node asking to be asked again.
fn worth_retrying(e: &ScanevmError) -> bool {
    match e {
        ScanevmError::Network(_) => true,
        ScanevmError::ApiError(m) => {
            let m = m.to_lowercase();
            m.contains("please retry") || m.contains("temporar") || m.contains("timeout")
        }
        _ => false,
    }
}

/// Blockscout's raw trace of the transaction (either shape).
async fn trace_from_blockscout(
    base: &str,
    hash: &str,
    chain_id: u64,
    notes: &mut Vec<String>,
) -> Option<Traced> {
    let url = format!("{base}/api/v2/transactions/{hash}/raw-trace");
    let note = match Http::new().get(&url, "blockscout").await {
        Ok((404, _)) => "blockscout: no such transaction (or not indexed yet)".to_string(),
        Ok((status, body)) if (200..300).contains(&status) => {
            match serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|v| read_trace(&v, chain_id))
                .filter(|t| t.frames > 0)
            {
                Some(summary) => {
                    return Some(Traced {
                        summary,
                        source: "blockscout",
                        host: host(base).to_string(),
                    })
                }
                None => "blockscout: no trace in the answer".to_string(),
            }
        }
        Ok((status, _)) => format!("blockscout: HTTP {status}"),
        Err(ScanevmError::RateLimited { .. }) => "blockscout: rate limited".to_string(),
        Err(e) => bare(&e),
    };
    notes.push(note);
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chains::resolve_chain;

    #[test]
    fn retries_only_what_may_pass_next_time() {
        assert!(worth_retrying(&ScanevmError::Network(
            "x: request timed out".into()
        )));
        assert!(worth_retrying(&ScanevmError::ApiError(
            "x: Temporary internal error. Please retry".into()
        )));
        assert!(!worth_retrying(&ScanevmError::ApiError(
            "x: the method trace_transaction does not exist/is not available".into()
        )));
    }

    // Network test (Blockscout, public RPC): cargo test -- --ignored
    #[tokio::test]
    #[ignore]
    async fn traces_a_mainnet_swap_over_blockscout() {
        let chain = resolve_chain("ethereum").unwrap();
        let reader = Reader::new(chain, None, true);
        // A Uniswap SwapRouter02 exactInputSingle (block 26,500,000).
        let hash = "0xf1ac0a1eb1d2743824c4b87c1f089ed2f68843521f0cc131910a3fdb21dbb0f3";
        let t = trace_tx(&reader, &chain, hash, None, true).await.unwrap();
        assert_eq!(t.source, "blockscout");
        assert!(!t.incomplete);
        let addrs: Vec<&str> = t.contracts.iter().map(|c| c.address.as_str()).collect();
        assert_eq!(
            addrs,
            [
                "0x68b3465833fb72a70ecdf485e0e4c7bd8665fc45",
                "0xc9321e88269f24974c8854891ca6f4760ffb0f37",
                "0xdac17f958d2ee523a2206206994597c13d831ec7",
                "0x4a8360633e3a04346bf2cfc1fe371293fbd4a836",
            ]
        );
        assert_eq!(
            (t.block, t.status.as_deref()),
            (Some(26_500_000), Some("success"))
        );
    }
}
