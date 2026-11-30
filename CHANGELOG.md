# Changelog

All notable changes to this project are documented here. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- **`tx <HASH> -c <CHAIN>`: every contract a transaction ran, with its source.** The
  contracts are listed in call order with their name, how each was entered (`call`,
  `staticcall`, `delegatecall`, `create`…), their proxy resolution (the implementation's
  row when it is listed, or a diamond's facet count) and where their verified source came
  from. `--save <dir>` downloads each verified contract's source into `NN-<Name>/`,
  numbered in call order; `--flatten` writes one `<NN>-<Name>.flat.sol` per contract, or
  all of them to stdout without `--save`. Source is fetched as `source` fetches it: the
  chain's provider order, with Etherscan only when you have configured a key. (This is
  not 0.2's `tx`, removed in 0.3.0: it lists contracts, not the transaction's details.)
- The list comes from the first source that answers: your own node (`--rpc <URL>`,
  `debug_traceTransaction` with callTracer, else `trace_transaction`), the chain's
  Blockscout raw trace, then public RPCs seen to trace (per-chain table, checked
  2026-11-30). With no trace, the receipt's contracts are listed (the one called and
  every event emitter, plus each proxy's implementation), marked **incomplete**. stderr
  says which source was used and what failed on the way.
- `tx --json` prints the scan core's tx report (`chain_id`, `hash`, `block`, `from`,
  `to`, `status`, `source`, `incomplete`, `frames`, `contracts`, `notes`), with
  `source_host`, and each contract's `resolution` and source `report` added.
- Only the host of an `--rpc` URL is printed (a key in its path, query or
  `user:password@` stays out of messages). An `--rpc` for another chain is refused
  (exit code 2). A traced list is cached once its block is 64 deep.

### Changed
- Exit code 7 (not found) also covers a transaction no RPC knows.

### Fixed
- `impl` no longer reports a contract as a `provider-hint` proxy of itself. Etherscan
  flags some contracts, Uniswap's SwapRouter02 among them, as proxies whose
  implementation is their own address; that hint is now ignored.

## [0.3.1]

**This patch release breaks scripts that call `scanevm contract …`.** scanevm only
fetches contract code now, so the five contract commands have moved up a level and the
`contract` command is gone.

### Changed
- **Breaking:** `source`, `abi`, `bytecode`, `impl` and `facets` are now top-level
  commands. Arguments, flags and `--json` output are unchanged. Drop the word `contract`:

  | 0.3.0 | 0.3.1 |
  |-------|-------|
  | `scanevm contract source <ADDR> -c <CHAIN>` | `scanevm source <ADDR> -c <CHAIN>` |
  | `scanevm contract abi …` | `scanevm abi …` |
  | `scanevm contract bytecode …` | `scanevm bytecode …` |
  | `scanevm contract impl …` | `scanevm impl …` |
  | `scanevm contract facets …` | `scanevm facets …` |

  There is no alias for the old form. `scanevm contract …` now fails with
  "unrecognized subcommand 'contract'" (exit code 2).
- Hints that suggest a command, for example the one for a diamond passed to
  `source --impl`, print the new form.

### Fixed
- Those hints now include the chain (`-c <chain>`), so they run as printed. They used
  to leave out the required `-c`.

## [0.3.0]

scanevm now does one thing, fetching on-chain contract code, and needs no API key: source
comes from Sourcify, Etherscan, Blockscout and Routescan, chain state from public RPCs,
and proxy detection follows the scan core's. `--json` output uses the scan service's
report shapes. See **Breaking** below before upgrading scripts.

### Removed
- **Breaking:** the chain-data commands `balance`, `txlist`, `transfers`, `gas`,
  `token`, `tx` and `block` are gone. scanevm now does one thing: fetch on-chain
  contract code (`contract source` / `abi` / `bytecode` / `impl` / `facets`).
  Exit code 7 ("no such block / tx") is retired with them.
- **Breaking:** the chains `moonbeam` (1284), `holesky` (17000) and `scroll-sepolia`
  (534351) are gone: Etherscan v2 no longer serves them and no working provider is
  left (holesky itself has been shut down). Their chain ids still work as bare ids.

### Added
- **Source from four providers, no key needed.** Sourcify, Etherscan, Blockscout and
  Routescan are asked in each chain's order, and the best match wins (Sourcify exact >
  Etherscan > Sourcify partial > Blockscout > Routescan); the fetch stops as soon as no
  later provider could do better. A provider that fails (rate limit, network) is
  recorded and the next one is asked. Without an Etherscan key, Etherscan is skipped
  and everything else works; with one, it joins as a source. Ported from the scan core.
- `contract abi` works with every provider (each returns the ABI with the source).
- The runtime code is read first: an EOA is "no contract code" (exit code 7, back with
  a new meaning), an EIP-7702 account names its delegate, and the codehash keys the
  local source cache.
- **Proxy detection ported from the scan core.** In order: EIP-7702 delegation,
  EIP-1167 minimal proxies (vanity variants too), EIP-1967 (told apart as `transparent`
  by the admin slot or `uups` by `proxiableUUID()`, admin reported), EIP-1967 beacons
  (`implementation()` or `childImplementation()`), EIP-1822, the legacy zeppelinos
  slot, Safe proxies (`masterCopy` at slot 0), diamonds via the loupe, selector routers
  and loupe-less diamonds via event replay, and a low-confidence `implementation()`
  call. When the chain can't be read or nothing matches, a provider's proxy hint
  (Etherscan, Sourcify or Blockscout) is used, as kind `provider-hint` with low
  confidence; this replaces v0.2's Etherscan-only fallback.
- `contract facets` fetches facets four at a time (a 43-facet diamond lists in under a
  minute cold, instead of three).

### Changed
- **Breaking:** `contract source --json` prints the scan core's report:
  `{target, chain_id, address, status, code, source: {meta}, attempts, error}`, where
  `meta` has the name, language, compiler, `provider`, `match`, `providers_tried`,
  `proxy_hint`, `deployment`, `license` and `files` (`path`, `file`, `bytes`, `main`).
  `file` is where `--save` writes it. The report is printed for unverified contracts
  too, and the exit code still says what happened.
- **Breaking:** `contract impl --json` prints the scan core's resolve report:
  `{target, chain_id, address, status, kind, variant, confidence, implementation,
  beacon, admin, facets, checked_at}` (plus `provider` for a `provider-hint`), with the
  core's kind names (`eip1967`, `eip1967-beacon`, `zeppelinos`, `safe`, `diamond`,
  `selector-router`, `implementation-call`, …). The table shows the kind, admin, beacon
  and confidence.
- **Breaking:** `contract bytecode --json` prints `{chain_id, address, codehash, size,
  delegation, code}` (as the scan service's `/code`) instead of `{address, bytecode}`.
- **Breaking:** `contract facets --json` prints the core's follow report:
  `{root, resolution, implementations}`, one source report per facet.
- Event replay for loupe-less diamonds runs only when the bytecode looks like a
  selector router, as in the core, and a failed log read is reported (exit code 3,
  with a hint that an Etherscan key reads logs reliably) instead of being taken as
  "no facets". Public RPCs are each tried for logs.
- A storage word with non-zero high bytes is no longer read as an address.
- `--save` maps unsafe source paths to safe ones (`..` becomes `__`, absolute paths
  become relative) instead of refusing them.
- No API key configured is no longer an error.
- The chain table now records, per chain, which verified-source providers to ask and
  in what order, a Blockscout instance and Routescan network where there is one, and
  public RPC endpoints. Seven chains are new: hyperevm, sonic, mantle, berachain,
  monad, xlayer and plasma. `polygon`'s currency is `POL`.
- Any numeric chain id (decimal or `0x` hex) is accepted, not only listed chains.
- **Breaking:** `scanevm chains --json` prints
  `{"chains": [{id, name, title, aliases, testnet, explorer, sources}]}` (the scan
  service's `/v1/chains`) instead of a bare array; the table shows each chain's sources.
- Proxy / diamond detection and `contract bytecode` read chain state over the
  chain's public RPCs first, falling back to Etherscan's proxy module when they all
  fail. Event logs (diamond replay) still come from Etherscan's logs API first, with a
  full-range `eth_getLogs` as the fallback. This spares the Etherscan rate limit and
  works on chains Etherscan no longer serves.

## [0.2.1]

### Added
- `contract bytecode --json` and `config show --json` (the latter never prints the
  full key — only a masked preview and an `api_key_set` flag), so every query
  command now has a `--json` form.
- Exit codes are documented at the bottom of `--help` and in the README.

### Changed
- `--sort` is now a validated `asc`/`desc` choice (shown in `--help`) instead of a
  free-form string.
- Addresses and transaction hashes are validated locally before any request, so a
  typo fails fast with a clear message instead of an opaque API error.
- `--limit` is bounded to 1–10000.
- Clarified `--help` text for `contract facets` (also handles non-EIP-2535 routers
  and can download sources) and `contract source --json` (metadata only).

## [0.2.0]

### Added
- **Proxy implementation resolution** — `contract source --impl` / `contract abi --impl`
  follow a proxy to its implementation and fetch *that* contract's source/ABI.
  Detection reads EIP-1967, EIP-1822 (UUPS), beacon, and legacy storage slots
  directly (works even when the explorer hasn't flagged the contract as a proxy).
- **`contract impl`** — resolve and print the implementation address behind a proxy.
- **`contract facets`** — enumerate the facets of a diamond / multi-facet proxy via
  DiamondLoupe `facets()`/`facetAddresses()`, EIP-2535 `DiamondCut` log replay, or
  `SelectorToFacetSet` log replay (Pendle-style custom routers). `--save` downloads
  every facet's source; `--abi` merges all facets' ABIs.
- **`contract source --flatten`** — concatenate a multi-file contract into a single output.
- **Local response cache** at `~/.scanevm/cache/` with per-query TTLs (set
  `SCANEVM_NO_CACHE=1` to disable). Verified source/ABI/bytecode are cached
  permanently; balances briefly.
- **Smart networking** — request/connect timeouts, a `User-Agent`, automatic retry
  with backoff honoring `Retry-After`, and client-side throttling under the rate limit.
- Richer `contract source` metadata (EVM version, constructor arguments) and a
  clear error for unverified contracts.

### Changed
- **Distinct exit codes per failure class** (usage/config 2, network 3, rate-limited 4,
  invalid key 5, API 6, not-found 7, not-verified 8) so scripts can branch on failures.
- Number formatting uses exact integer math — fixes wrong amounts for tokens with
  more than 18 decimals and precision loss on large values.
- Tables size to content and only wrap to fit the terminal (no more compressed addresses).

### Security
- The API key is no longer leaked to stderr via HTTP error messages (the request
  URL is sanitized).
- The config file is written with `0600` permissions on Unix.

## [0.1.0]

- Initial release: `contract source`/`abi`/`bytecode`, `balance`, `txlist`,
  `transfers`, `gas`, `token`, `tx`, `block`, `chains`, `config` across many EVM chains.
