# Report 2

## Part A: What AI helped me improve

**1. I hadn't accounted for all the remaining accounts.**

In Report 1 I counted the per-market cost as Market PDA + GM token mint + unique price feeds. AI pointed out that `execute_glv_deposit` also passes two more sets of accounts that grow with the GLV: swap-path markets and virtual inventory accounts. These count against the **64** account limit too, so the real layout is closer to `2N + feeds + swap_markets + virtual_inventories`. Agree. For a simple single-market deposit these two are usually small or zero, so my number isn't far off, but it means my **13 markets** is a best case.

**2. The existing `Oracle` account can replace my dedicated keeper PDA.**

My **Part B** proposed a keeper that reads Pyth/Chainlink off-chain and writes prices into a new PDA, which adds a new trusted price source (I listed this as a drawback).

AI pointed out the program already has an `Oracle` account with a `PriceMap` field, plus existing instructions to set prices from feeds (`set_prices_from_price_feed`), clear them, and check their age. Today `execute_glv_deposit` does load feeds → use → wipe in one instruction, which is why the feed accounts have to sit in the same transaction. The idea is to split it: load all prices into the `Oracle` in one transaction (still validated on-chain from the real feeds), then run `execute_glv_deposit` reading straight from the `Oracle` with no feeds, and clear afterwards. Agree, this is better than my PDA. It drops the feeds from execute without adding a new trusted writer, and it reuses code that already exists.

**3. Helped write a test with 13 markets.**

AI helped me write a localnet test: set up a GLV with **13 markets** and call `execute_glv_deposit`, which reproduces the failure at the account limit instead of only inferring it from a mainnet transaction. Agree, it turns the claim into something I can show.

## Part B: Where AI misled me

**1. It said price loading could be split across transactions, but the code blocks that.**

The split idea needs every token's price loaded into the `Oracle` before execute. For a large GLV that's more feed accounts than fit in one transaction, so I asked whether the loading itself could span multiple transactions. AI said yes, they'd accumulate into the same `PriceMap`. But `set_prices_from_price_feed` starts by requiring the map to be empty first, so a second write fails until you clear it. It's **single-shot** today, and accumulating would need that check changed. AI only corrected this once I asked. It assumed the behaviour from the function's shape without checking the guard.

**2. "No new trust" for the split was overstated.**

AI framed the `Oracle` split as changing nothing about trust. The price source is the same, but splitting does add an assumption: safety now depends on `max_age` being set sensibly and on nobody else writing to the `Oracle` between the load and the execute. It's the same source with a new timing assumption. Small thing, but worth catching.

**3. It suggested a consistency check (`rev`) that can't actually be used here.**

For the stale market data risk in **Solution 2**, AI suggested using each market's revision counter (`rev`): record it during the partial sums and check it at the end to see if a deposit or withdrawal changed the market in between. But checking it at the end means reading every market again in the final instruction, which brings back the exact **O(n)** account problem the split was meant to avoid. So the check doesn't do what it was meant to. AI agreed once I pointed it out. What actually works without **O(n)** is a rough time window (reject if too many slots pass between the first partial sum and the finalize), which is weaker than the per-market guarantee it seemed to offer.

## Part C: Judgment AI can't provide

**1. What to ship, and in what order.**

My call is to go with **Solution 1**, **Part A** first then **Part B**. Part A (store GM supply on the Market PDA and drop the mint accounts) is self-contained, adds no new moving parts, and helps on its own. Part B (pre-load prices and split `execute_glv_deposit`) comes after, since it adds keeper coordination and a staleness window. I wouldn't build **Solution 2**. It's the only option that fully removes the limit, but the extra state, the multi-step finalize, and the drift safeguards aren't worth it for what's actually needed.

**2. Part B's staleness window is fine as the protocol already has it.**

This is a judgment, not something the code states. The program already accepts prices being a little old through its existing `max_age` check. Part B leans on that same tolerance instead of inventing a new one, so it doesn't push the risk past what the protocol already accepts elsewhere. Deciding the existing window is also right for GLV valuation needs someone who knows how GMX runs its keepers and how often prices update. AI can only tell me the check exists.

**3. Staying O(n) is fine for what a GLV is for.**

**Solution 1** is still **O(n)**, since the per-market Market PDA never goes away, so there's always a ceiling. But that ceiling (roughly **30 to 40 markets** after Part A and B) is well past what a single GLV is realistically meant to hold. Better to accept an **O(n)** design with a comfortable ceiling than pay for a full **O(1)** redesign to support a market count no GLV will use. This is more of a product call, not a technical one.
