# Report 1

## Issue

**GLV (GMX Liquidity Vault) operations start failing once a GLV manages more than \~12 markets.**

## Root cause analysis

Since the issue appears as the number of markets managed by a GLV increases, I'd first check whether any of the following constraints are being hit:

1.  Size limit of the PDAs used by GLV.
2.  Solana transaction size limit (1232 bytes).
3.  Maximum number of accounts per txn of 64.

Out of these, I don't expect (2) to be the issue since Address Lookup Tables (ALTs) should provide sufficient leeway. So I'd investigate in the order **1 → 3 → 2**.

### 1. Analyzing the PDA

Each GLV has a corresponding PDA (let's call it **Glv**) that manages its state. The `Glv` account contains a `markets` field that stores the market-specific details the GLV comprises.

The `markets` map has a capacity of **96 elements**, presumably chosen so that the total account size stays below the **10 KB `init` constraint**.

Since the PDA can store up to **96 markets**, this is well above the \~12 market limitation described in the issue and is therefore **not the bottleneck**.

### 3. Analyzing the accounts used in ixs

#### `initialize_glv`

Requires 8 context accounts plus remaining accounts.

For each market:

-   Market PDA
-   Market token account
-   Market token vault account

Total accounts:

``` text
8 + (3 × number_of_markets)
```

This limits initialization to roughly **18 markets**, but additional markets can later be added through `insert_glv_market`, so this is not the observed limitation.

#### `toggle_glv_market_flag`, `update_glv_config`, `insert_glv_market`, `remove_glv_market`

These ixs do not use remaining accounts, so the account count stays well below the 64-account limit.

#### `create_glv_deposit`

Creates a deposit account and escrows user funds. The number of accounts remains constant.

#### `execute_glv_deposit`

This is where the issue appears.

To mint GLV tokens, the ix first calculates the current value of the GLV. For every market it requires:

-   Market PDA
-   Market token account

And set of unique Price feed for the markets + long/short tokens.

Approximate account usage:

``` text
24 fixed accounts + (2 × number_of_markets) + (number_of_index_tokens + 2)

// assuming each index token is unique
26 fixed accounts + (3 × number_of_markets)
```

This reaches the 64-account limit at **13 markets**. If additional accounts such as `ComputeBudgetProgram` or `AssociatedTokenProgram` are present, the practical limit becomes **12 markets**.

Therefore, the observed limit is caused by `execute_glv_deposit` hitting Solana's 64-account txn limit.

The same issue likely exists in ixs that perform the same valuation logic, especially `execute_glv_withdrawal`.

Since this is already deployed in production, I verified it using an existing txn.

txn inspected: <https://solscan.io/tx/4MNhtF1vJVG4emCCvHsnmoCA7DtgFNJkQkZWETkD2uuNzimcFuBCUmyK6jyfWdrFpi7EnmjsNkHLq7nc3xnmZBm5>

The txn contains a GLV with **12 markets** and uses **62 accounts**, confirming that a 13th market would exceed the limit.

If I wanted to reproduce the exact error locally, I'd write a test that creates a GLV with 13 markets on localnet.

------------------------------------------------------------------------

## Proposed solutions

There are two broad approaches:

1.  Aggregate data from accounts that scale with the number of markets.
2.  Split the ix into multiple smaller ixs.

### Solution 1: Reduce per-market accounts

Each market currently requires:

-   Market PDA
-   GM token mint
-   Price feed

#### Part A: Remove GM Mint accounts

The GM Mint account is only read to determine the current token supply.

Instead, the Market PDA could store the current GM token supply as a separate field removing the need for mint accounts to be passed. Each time the GM token supply changes, the Market PDA would be updated.

However, while minting only happens through the Store program, tokens can be burned by anyone. Storing supply in the PDA would therefore become inaccurate after external burns.

This burn is a voluntary action user can perform and does not reduce the value of the GM token. Hence the protocol does not need to recognize this change.

#### Part B: Use a combined price-feed PDA

Instead of reading one oracle account per token, a dedicated keeper reads price feeds of pyth/chainlink and writes prices into a single PDA.

The program then reads prices from only one account.

**Pros**

-   Only Market PDAs scale with the number of markets.
-   Practical limit increases from roughly **12 → 34 markets**.

**Drawbacks**

-   Still an **O(n)** solution.
-   A dedicated keeper introduces an trust & additional operational dependency.

### Solution 2: Split valuation across multiple ixs

Instead of calculating the full `glv_value` in one ix:

**Partial Sum**

-   Each ix processes a subset of markets (10 to 12).
-   Stores partial values with timestamp validity.

**Finalize Deposit**

-   Uses the partial values to calculate the full `glv_value` and mints GLV tokens.

**Pros**

-   Individual ixs become **O(1)**.

**Cons**

Because valuation is now spread across several txns instead of a single atomic one, both the `price data` and the underlying `market data` can go stale between the partial-sum ixs and finalization.

## Conclusion / Recommendation

Since `glv_value` depends on **N independent live values**, it cannot be computed correctly without reading every market. This remains fundamentally an **O(n)** problem, so there will always be an upper bound on the number of markets a GLV can support.

### Recommendation

-   Implement **Part A** of Solution 1 to increase the limit from approximately **12 → 23 markets**.
-   Since operating a dedicated price-feed keeper adds complexity/trust dependency, defer the implementation **Part B**.

There is also an active proposal to increase Solana's account limit from **64 → 128**:

<https://github.com/anza-xyz/agave/blob/v3.1.8/feature-set/src/lib.rs#L1652>

Depending on urgency, GMX could choose to defer these changes and simply accept the current \~12 market limit until the higher account limit becomes available.
