# GMX Solana Take-Home — GLV market limit

Root-cause analysis and fix design for the GLV `~12`-market limit, plus a localnet test that reproduces it.

## Contents

- **Report 1** — root cause of the limit and the proposed solutions.
- **Report 2** — reflection on working with AI: what it improved, where it misled me, and the judgment calls it couldn't make.
- **`glv_market_limit.rs`** — the localnet test that reproduces the limit.
- **`anchor.toml`** — localnet setup for the test (extra oracle accounts added).

## Time spent

Roughly **22 hours** total: **16 hours independent** and **6 hours with AI**.

## AI tools used

Claude Code (Opus).

## Running the test

The test grows a GLV one market at a time and finds the count at which `execute_glv_deposit` stops fitting in a single transaction. Two changes to the local setup are needed for it to run and to reflect mainnet.

**1. Restore the mainnet 64 account-lock cap.**

A local validator activates all features at genesis, which raises the cap from 64 to 128. `Anchor.toml` `[test.validator]` must deactivate `increase_tx_account_lock_limit` so the mainnet cap of 64 applies. Without this, no lock failure is observed and the deposit executes well past 13 markets.

**2. Skip the oracle-freshness gate under `test-only` in `programs/store/src/ops/glv.rs`.**

A GLV deposit requires the oracle prices to be at least as new as the deposit request (the min-oracle-ts gate, `validate_min_oracle_ts`). The test executes against frozen, cloned Pyth push feeds whose timestamps predate the freshly-created deposit, so this gate has to be skipped behind the `test-only` feature:

```rust
// Under `test-only`, skip the "prices must be at least as new as the
// request" gate so tests can execute against frozen (cloned) price feeds
// whose timestamps predate the freshly-created action. Returning `None`
// makes `validate_min_oracle_ts` a no-op (see `states/oracle/time.rs`).
#[cfg(feature = "test-only")]
{
    return Ok(None);
}
#[cfg(not(feature = "test-only"))]
// ... existing logic
```

This is gated by `#[cfg(feature = "test-only")]`.
With both in place, the test reports **12 markets execute OK** and the **13th fails with `TooManyAccountLocks`**.
