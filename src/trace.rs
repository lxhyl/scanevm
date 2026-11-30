//! The contracts a transaction ran, read from a call trace or, without one,
//! its receipt (port of the scan core's corejs/src/txtrace.ts).
//!
//! Two trace shapes:
//!   - geth's callTracer (`debug_traceTransaction`; Blockscout's raw-trace on
//!     some instances): one frame `{type, from, to, gasUsed, error?, calls?}`,
//!     nested;
//!   - parity's `trace_transaction` (Blockscout's raw-trace on others): a flat
//!     list of `{type: call | create | suicide, action, result, subtraces,
//!     traceAddress, error?}` in call order.
//!
//! Both list frames in call order (pre-order), which is the order contracts
//! are kept in.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One contract the transaction ran.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceContract {
    /// Lowercase `0x` address.
    pub address: String,
    /// Shallowest depth it ran at (0: the transaction's own `to`, or the
    /// contract it created).
    pub depth: usize,
    /// How it was entered (call, staticcall, delegatecall, callcode, create,
    /// create2; `log` from a receipt), first seen first.
    pub kinds: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct TraceSummary {
    pub contracts: Vec<TraceContract>,
    /// Frames in the trace.
    pub frames: usize,
    /// The top frame: who sent it, what it called (or created), whether it
    /// reverted.
    pub from: Option<String>,
    pub to: Option<String>,
    pub reverted: bool,
}

struct Frame<'a> {
    depth: usize,
    kind: String,
    address: Option<&'a str>,
    /// No code ran: gasUsed 0 and nothing called (an account without code, or
    /// a value transfer).
    no_code: bool,
}

/// A `0x` address of 40 hex digits.
pub fn is_address(s: &str) -> bool {
    s.len() == 42
        && (s.starts_with("0x") || s.starts_with("0X"))
        && s[2..].bytes().all(|b| b.is_ascii_hexdigit())
}

/// A chain's own precompile ranges (inclusive, 40 lowercase hex digits), as
/// the scan core's chains.toml lists them: HyperEVM's HyperCore precompiles.
fn chain_precompiles(chain_id: u64) -> &'static [(&'static str, &'static str)] {
    match chain_id {
        999 => &[(
            "0000000000000000000000000000000000000800",
            "0000000000000000000000000000000000000813",
        )],
        _ => &[],
    }
}

/// True for a precompile: addresses up to 0x3ff on every EVM chain (no code
/// to read), or one of the chain's own ranges. `address` is a lowercase `0x`
/// address.
pub fn is_precompile(address: &str, chain_id: u64) -> bool {
    let h = address.trim_start_matches("0x");
    if h.len() != 40 {
        return false;
    }
    // Fixed-width lowercase hex compares like the number it spells.
    if h[..37].bytes().all(|b| b == b'0') && h.as_bytes()[37] <= b'3' {
        return true;
    }
    chain_precompiles(chain_id)
        .iter()
        .any(|(lo, hi)| h >= *lo && h <= *hi)
}

fn is_zero(v: &Value) -> bool {
    match v {
        Value::String(s) => matches!(s.as_str(), "0x0" | "0x" | "0"),
        Value::Number(n) => n.as_u64() == Some(0),
        _ => false,
    }
}

fn call_tracer_frames(root: &Value) -> Vec<Frame<'_>> {
    // Pre-order without recursion (a trace can nest 1024 deep).
    let mut out = Vec::new();
    let mut stack = vec![(root, 0usize)];
    while let Some((f, depth)) = stack.pop() {
        if !f.is_object() {
            continue;
        }
        let calls = f["calls"].as_array();
        let n_calls = calls.map_or(0, Vec::len);
        out.push(Frame {
            depth,
            kind: f["type"].as_str().unwrap_or("call").to_lowercase(),
            address: f["to"].as_str(),
            no_code: is_zero(&f["gasUsed"]) && n_calls == 0,
        });
        for c in calls.into_iter().flatten().rev() {
            stack.push((c, depth + 1));
        }
    }
    out
}

fn parity_frames(list: &[Value]) -> Vec<Frame<'_>> {
    let mut out = Vec::new();
    for t in list {
        if !t.is_object() {
            continue;
        }
        let depth = t["traceAddress"].as_array().map_or(0, Vec::len);
        let (a, r) = (&t["action"], &t["result"]);
        out.push(match t["type"].as_str() {
            Some("create") => Frame {
                depth,
                kind: a["creationMethod"]
                    .as_str()
                    .unwrap_or("create")
                    .to_lowercase(),
                address: r["address"].as_str(),
                no_code: false,
            },
            Some("call") => Frame {
                depth,
                kind: a["callType"].as_str().unwrap_or("call").to_lowercase(),
                address: a["to"].as_str(),
                no_code: is_zero(&r["gasUsed"]) && t["subtraces"].as_u64().unwrap_or(0) == 0,
            },
            // suicide / selfdestruct (the beneficiary runs nothing), reward
            other => Frame {
                depth,
                kind: other.unwrap_or("").to_lowercase(),
                address: None,
                no_code: true,
            },
        });
    }
    out
}

fn lower_address(v: &Value) -> Option<String> {
    v.as_str()
        .filter(|s| is_address(s))
        .map(str::to_ascii_lowercase)
}

/// Read a trace in either shape. Contracts are kept in the order they first
/// ran; precompiles and accounts where no code ran are left out, except the
/// top frame's own address, which is always kept (it is what the transaction
/// named). `None` when `raw` is no trace at all.
pub fn read_trace(raw: &Value, chain_id: u64) -> Option<TraceSummary> {
    let (frames, from, to, reverted) = if let Some(list) = raw.as_array() {
        let top = list
            .iter()
            .find(|t| t["traceAddress"].as_array().is_some_and(Vec::is_empty))
            .or_else(|| list.first())
            .filter(|t| t.is_object())?;
        let to = if top["type"] == "create" {
            &top["result"]["address"]
        } else {
            &top["action"]["to"]
        };
        (
            parity_frames(list),
            lower_address(&top["action"]["from"]),
            lower_address(to),
            !top["error"].is_null(),
        )
    } else if raw["type"].is_string() {
        (
            call_tracer_frames(raw),
            lower_address(&raw["from"]),
            lower_address(&raw["to"]),
            !raw["error"].is_null(),
        )
    } else {
        return None;
    };

    let mut contracts: Vec<TraceContract> = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    for f in &frames {
        let Some(address) = f.address.filter(|a| is_address(a)) else {
            continue;
        };
        let address = address.to_ascii_lowercase();
        if f.depth > 0 && (f.no_code || f.kind == "suicide" || f.kind == "selfdestruct") {
            continue;
        }
        if is_precompile(&address, chain_id) {
            continue;
        }
        match seen.get(&address) {
            None => {
                seen.insert(address.clone(), contracts.len());
                contracts.push(TraceContract {
                    address,
                    depth: f.depth,
                    kinds: vec![f.kind.clone()],
                });
            }
            Some(&i) => {
                let c = &mut contracts[i];
                c.depth = c.depth.min(f.depth);
                if !c.kinds.contains(&f.kind) {
                    c.kinds.push(f.kind.clone());
                }
            }
        }
    }
    Some(TraceSummary {
        contracts,
        frames: frames.len(),
        from,
        to,
        reverted,
    })
}

/// Without a trace, a receipt still names some contracts: the one the
/// transaction called (or created) and every one that emitted an event, in
/// log order.
pub fn read_receipt(rc: &Value, chain_id: u64) -> Vec<TraceContract> {
    let mut out: Vec<TraceContract> = Vec::new();
    let to = lower_address(&rc["to"]);
    if let Some(top) = to.clone().or_else(|| lower_address(&rc["contractAddress"])) {
        out.push(TraceContract {
            address: top,
            depth: 0,
            kinds: vec![if to.is_some() { "call" } else { "create" }.to_string()],
        });
    }
    for l in rc["logs"].as_array().into_iter().flatten() {
        let Some(a) = lower_address(&l["address"]) else {
            continue;
        };
        if !out.iter().any(|c| c.address == a) && !is_precompile(&a, chain_id) {
            out.push(TraceContract {
                address: a,
                depth: 1,
                kinds: vec!["log".to_string()],
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const A: &str = "0x1111111111111111111111111111111111111111";
    const B: &str = "0x2222222222222222222222222222222222222222";
    const C: &str = "0x3333333333333333333333333333333333333333";
    const EOA: &str = "0x4444444444444444444444444444444444444444";
    const ECRECOVER: &str = "0x0000000000000000000000000000000000000001";

    fn addrs(t: &TraceSummary) -> Vec<&str> {
        t.contracts.iter().map(|c| c.address.as_str()).collect()
    }

    #[test]
    fn call_tracer_keeps_call_order_and_merges_repeats() {
        // A calls B (which delegatecalls C), staticcalls ecrecover, sends value
        // to an EOA, then calls B again with a staticcall.
        let raw = json!({
            "type": "CALL", "from": EOA, "to": "0x1111111111111111111111111111111111111111", "gasUsed": "0x5208",
            "calls": [
                {"type": "CALL", "from": A, "to": B, "gasUsed": "0x100",
                 "calls": [{"type": "DELEGATECALL", "from": B, "to": C, "gasUsed": "0x50"}]},
                {"type": "STATICCALL", "from": A, "to": ECRECOVER, "gasUsed": "0xbb8"},
                {"type": "CALL", "from": A, "to": EOA, "gasUsed": "0x0", "value": "0x1"},
                {"type": "STATICCALL", "from": A, "to": B, "gasUsed": "0x20"}
            ]
        });
        let t = read_trace(&raw, 1).unwrap();
        assert_eq!(t.frames, 6);
        assert_eq!(addrs(&t), [A, B, C]);
        assert_eq!(t.contracts[1].kinds, ["call", "staticcall"]);
        assert_eq!(t.contracts[2].depth, 2);
        assert_eq!(t.from.as_deref(), Some(EOA));
        assert!(!t.reverted);
    }

    #[test]
    fn parity_traces_read_the_same() {
        // The shape Blockscout's raw-trace returned for a Uniswap swap.
        let raw = json!([
            {"type": "call", "traceAddress": [], "subtraces": 1,
             "action": {"callType": "call", "from": EOA, "to": A}, "result": {"gasUsed": "0x18b5f"}},
            {"type": "call", "traceAddress": [0], "subtraces": 0,
             "action": {"callType": "staticcall", "from": A, "to": B}, "result": {"gasUsed": "0xa00"}},
            {"type": "create", "traceAddress": [1], "subtraces": 0,
             "action": {"from": A, "creationMethod": "create2"}, "result": {"address": C, "gasUsed": "0x10"}},
            {"type": "suicide", "traceAddress": [2], "subtraces": 0,
             "action": {"address": C, "refundAddress": EOA}},
            {"type": "call", "traceAddress": [3], "subtraces": 0,
             "action": {"callType": "call", "from": A, "to": EOA}, "result": {"gasUsed": "0x0"}}
        ]);
        let t = read_trace(&raw, 1).unwrap();
        assert_eq!(t.frames, 5);
        assert_eq!(addrs(&t), [A, B, C]);
        assert_eq!(t.contracts[2].kinds, ["create2"]);
        assert_eq!(t.to.as_deref(), Some(A));
    }

    #[test]
    fn the_top_frame_is_kept_and_reverts_are_seen() {
        // A plain transfer to an account without code is still what the tx named.
        let raw = json!({"type": "CALL", "from": A, "to": EOA, "gasUsed": "0x0", "error": "execution reverted"});
        let t = read_trace(&raw, 1).unwrap();
        assert_eq!(addrs(&t), [EOA]);
        assert!(t.reverted);
    }

    #[test]
    fn not_a_trace() {
        assert!(read_trace(&json!(null), 1).is_none());
        assert!(read_trace(&json!([]), 1).is_none());
        assert!(read_trace(&json!({"message": "Not found"}), 1).is_none());
    }

    #[test]
    fn precompiles() {
        assert!(is_precompile(ECRECOVER, 1));
        assert!(is_precompile(
            "0x00000000000000000000000000000000000003ff",
            1
        ));
        assert!(!is_precompile(
            "0x0000000000000000000000000000000000000400",
            1
        ));
        let hypercore = "0x0000000000000000000000000000000000000805";
        assert!(is_precompile(hypercore, 999));
        assert!(!is_precompile(hypercore, 1));
        assert!(!is_precompile(A, 999));
    }

    #[test]
    fn receipts_name_the_callee_and_event_emitters() {
        let rc = json!({
            "to": A, "contractAddress": null, "status": "0x1",
            "logs": [{"address": B}, {"address": A}, {"address": C}, {"address": B}]
        });
        let cs = read_receipt(&rc, 1);
        let got: Vec<_> = cs
            .iter()
            .map(|c| (c.address.as_str(), c.depth, c.kinds[0].as_str()))
            .collect();
        assert_eq!(got, [(A, 0, "call"), (B, 1, "log"), (C, 1, "log")]);

        let create = json!({"to": null, "contractAddress": C, "logs": []});
        assert_eq!(read_receipt(&create, 1)[0].kinds, ["create"]);
    }
}
