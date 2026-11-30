pub mod chains;
pub mod config;
pub mod contract;
pub mod tx;

/// clap value parser: accept a 20-byte hex address (`0x` + 40 hex chars).
/// Rejects malformed input locally instead of sending a doomed request.
pub fn parse_address(s: &str) -> Result<String, String> {
    let t = s.trim();
    let valid = t.len() == 42
        && (t.starts_with("0x") || t.starts_with("0X"))
        && t[2..].bytes().all(|b| b.is_ascii_hexdigit());
    if valid {
        Ok(t.to_string())
    } else {
        Err(format!(
            "invalid address '{s}' (expected 0x followed by 40 hex chars)"
        ))
    }
}

/// clap value parser: accept a transaction hash (`0x` + 64 hex chars),
/// lowercased.
pub fn parse_tx_hash(s: &str) -> Result<String, String> {
    let t = s.trim();
    let valid = t.len() == 66
        && (t.starts_with("0x") || t.starts_with("0X"))
        && t[2..].bytes().all(|b| b.is_ascii_hexdigit());
    if valid {
        Ok(format!("0x{}", t[2..].to_ascii_lowercase()))
    } else {
        Err(format!(
            "invalid transaction hash '{s}' (expected 0x followed by 64 hex chars)"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tx_hash_validation() {
        let h = "0xF1AC0A1EB1D2743824C4B87C1F089ED2F68843521F0CC131910A3FDB21DBB0F3";
        assert_eq!(parse_tx_hash(h).unwrap(), h.to_lowercase());
        assert!(parse_tx_hash(&h[..65]).is_err()); // too short
        assert!(parse_tx_hash(&h[2..]).is_err()); // no 0x
        assert!(parse_tx_hash(
            "ethereum:0xf1ac0a1eb1d2743824c4b87c1f089ed2f68843521f0cc131910a3fdb21dbb0f3"
        )
        .is_err());
        assert!(parse_tx_hash("0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48").is_err());
        // an address
    }

    #[test]
    fn address_validation() {
        assert!(parse_address("0xA0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48").is_ok());
        assert!(parse_address("0x0000000000000000000000000000000000000000").is_ok());
        assert!(parse_address("A0b86991c6218b36c1d19D4a2e9Eb0cE3606eB48").is_err()); // no 0x
        assert!(parse_address("0x1234").is_err()); // too short
        assert!(parse_address("0xZZ...").is_err()); // non-hex
    }
}
