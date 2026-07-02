//! Exploratory test: grows a GLV one market at a time to find the count at which
//! `execute_glv_deposit` no longer fits in a single transaction.
//!
//! Executing a GLV deposit revalues the whole basket, so it references every market
//! (`Market` + GM mint + index price feed) in one tx. The binding limit is Solana's
//! 64 account-lock cap. To hit the *lock* limit (not the 1232-byte size limit) every
//! account must be ALT-compressible, so this test mirrors mainnet: real Pyth push
//! feeds (deterministic `PriceUpdateV2` PDAs cloned via `Anchor.toml`), all placed in
//! an ALT.
//!
//! Note: the 64 cap only holds while `increase_tx_account_lock_limit` is INACTIVE. A
//! local validator activates all features (cap 128), so `Anchor.toml` deactivates it
//! to restore the mainnet 64. With that the wall is exact: 12 markets execute OK, the
//! 13th fails with `TooManyAccountLocks`.
//!
//! Since the cloned feeds are frozen, a few orthogonal staleness gates are relaxed
//! (the deposit's `oracle_updated_after` check and the global oracle age/heartbeat
//! gates); the actual price values don't matter for a position-less deposit.

use std::{collections::HashMap, str::FromStr};

use gmsol_sdk::{
    client::{
        ops::{
            AddressLookupTableOps, ConfigOps, ExchangeOps, GlvOps, MarketOps, SystemProgramOps,
            TokenConfigOps,
        },
        pull_oracle::PullOraclePriceConsumer,
    },
    constants::MARKET_USD_UNIT,
};
use gmsol_solana_utils::make_bundle_builder::MakeBundleBuilder;
use gmsol_utils::{
    config::AmountKey, glv::GlvMarketFlag, market::MarketConfigKey, oracle::PriceProviderKind,
    token_config::UpdateTokenConfigParams,
};
use solana_sdk::{address_lookup_table::AddressLookupTableAccount, pubkey::Pubkey};

use crate::anchor_test::setup::{current_deployment, Deployment};

/// Total number of index markets to create (a few past the expected wall at 13).
const N_MAX: usize = 15;
/// Number of markets the GLV starts with before we begin measuring.
const START: usize = 8;
/// GLV index (kept distinct from the shared GLV created in setup at index 0).
const GLV_INDEX: u16 = 100;
/// Pyth push oracle program; sponsored `PriceUpdateV2` feeds are PDAs under it.
const PYTH_PUSH_ORACLE: &str = "pythWSnswVUd12oZpeFP8e9CVaEqJg25g1Vtc2biRsT";
/// Huge staleness tolerance (~126 years) so frozen cloned feeds validate.
const HUGE_AGE: u64 = 4_000_000_000;
/// Per-token heartbeat (10 years) — the Pyth per-feed age gate
/// (`token_config.heartbeat_duration()`); must exceed the cloned feeds' age.
const HUGE_HEARTBEAT: u32 = 315_360_000;

/// Real Pyth mainnet feed IDs (hex). Their sponsored push accounts are cloned in
/// `Anchor.toml` and derivable via [`sponsored_feed`]. Must have >= `N_MAX` entries.
const FEEDS: &[&str] = &[
    "e62df6c8b4a85fe1a67db44dc12de5db330f7ac66b72dc658afedf0f4a415b43", // BTC
    "ff61491a931112ddf1bd8147cd1b641375f79f5825126d665480874634fd0ace", // ETH
    "ef0d8b6fda2ceba41da15d4095d1da392a0d2f8ed0c6c7bc0f4cfac8c280b56d", // SOL
    "2f95862b045670cd22bee3114c39763a4a08beeb663b145d283c31d7d1101c4f", // BNB
    "ec5d399846a9209f3fe5881d70aae9268c94339ff9817e8d18ff19fa05eea1c8", // XRP
    "2a01deaec9e51a579277b34b122399984d0bbf57e2458a7e42fecd2829867a0d", // ADA
    "dcef50dd0a4cd2dcc17e45df1676dcb336a11a61c69df7a0299b0150c672d25c", // DOGE
    "93da3352f9f1d105fdfe4971cfa80e9dd777bfc5d0f683ebb6e1294b92137bb7", // AVAX
    "ca3eed9b267293f6595901c734c7525ce8ef49adafe8284606ceb307afa2ca5b", // DOT
    "8ac0c70fff57e9aefdf5edf44b51d62c2d433653cbb2cf5cc06bb115af04d221", // LINK
    "6e3f3fa8253588df9326580180233eb791e03b443a3ba7a1d892e73874e19a54", // LTC
    "3dd2b63686a450ec7290df3a1e0b583c0481f651351edfa7636f39aed55cf8a3", // BCH
    "b00b60f88b03a6a625a8d1c048c3f66653edf217439983d037e7222c4e612819", // ATOM
    "78d185a741d07edb3412b09008b7c5cfb9bbbd7d568bf00ba737b456ba171501", // UNI
    "7f5cc8d963fc5b3d2ae41fe5685ada89fd4f14b435f8050f28c7fd409f40c2d8", // ETC
];

/// Parse a 64-char hex feed id into a `Pubkey`.
fn feed(hex: &str) -> Pubkey {
    let mut bytes = [0u8; 32];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).expect("valid hex feed id");
    }
    Pubkey::new_from_array(bytes)
}

/// Derive the sponsored Pyth push `PriceUpdateV2` account for a feed id
/// (`PDA([shard=0, feed_id], pyth_push_oracle)`) — the deterministic, ALT-able
/// account the validator clones.
fn sponsored_feed(feed_id: &Pubkey) -> Pubkey {
    let push = Pubkey::from_str(PYTH_PUSH_ORACLE).unwrap();
    Pubkey::find_program_address(&[&0u16.to_le_bytes(), feed_id.as_ref()], &push).0
}

#[tokio::test]
async fn glv_market_limit() -> eyre::Result<()> {
    let deployment = current_deployment().await?;
    let _guard = deployment.use_accounts().await?;
    let span = tracing::info_span!("glv_market_limit");
    let _enter = span.enter();

    let keeper = deployment.user_client(Deployment::DEFAULT_KEEPER)?;
    let user = deployment.user_client(Deployment::DEFAULT_USER)?;
    let store = &deployment.store;
    let oracle = &deployment.oracle();
    let token_map = deployment.token_map();

    let fbtc = deployment.token("fBTC").expect("fBTC token").address;
    let usdg = deployment.token("USDG").expect("USDG token").address;
    let fbtc_feed = deployment.token("fBTC").unwrap().config.feed_id;
    let usdg_feed = deployment.token("USDG").unwrap().config.feed_id;
    assert!(FEEDS.len() >= N_MAX, "need at least N_MAX distinct feeds");

    // Top up keeper (market/GLV/ALT rent) and user (deposit escrows).
    deployment
        .client
        .transfer(&keeper.payer(), 200_000_000_000)?
        .send()
        .await?;
    deployment
        .client
        .transfer(&user.payer(), 20_000_000_000)?
        .send()
        .await?;

    // Relax global oracle staleness gates so the frozen cloned push feeds
    // validate (their timestamps span seconds-to-months old at clone time).
    keeper
        .insert_global_amount_by_key(store, AmountKey::OracleMaxAge, &HUGE_AGE)
        .send_without_preflight()
        .await?;
    keeper
        .insert_global_amount_by_key(store, AmountKey::OracleMaxTimestampRange, &HUGE_AGE)
        .send_without_preflight()
        .await?;
    // The long/short tokens (fBTC/USDG) are read from cloned push feeds too, but
    // keep setup's default 30s heartbeat. Re-point them at their Pyth feed with a
    // large heartbeat (raw prices, no adjustment/deviation) so they also validate.
    for name in ["fBTC", "USDG"] {
        let token = deployment.token(name).expect("token");
        let config = UpdateTokenConfigParams::default()
            .update_price_feed(&PriceProviderKind::Pyth, token.config.feed_id, None)?
            .with_expected_provider(PriceProviderKind::Pyth)
            .with_heartbeat_duration(HUGE_HEARTBEAT)
            .with_precision(token.config.precision);
        keeper
            .insert_token_config(store, &token_map, name, &token.address, config, true, false)
            .send_without_preflight()
            .await?;
    }
    tracing::info!("funded accounts, relaxed oracle staleness gates, bumped fBTC/USDG heartbeat");

    // ---- 1. Create N_MAX synthetic index tokens, each with its OWN Pyth feed. ----
    let index_tokens: Vec<Pubkey> = (0..N_MAX)
        .map(|i| {
            let mut bytes = [0xA1u8; 32];
            bytes[0] = i as u8;
            Pubkey::new_from_array(bytes)
        })
        .collect();

    let mut bundle = keeper.bundle();
    for (i, idx) in index_tokens.iter().enumerate() {
        // Minimal config: no price adjustment / max-deviation (see earlier notes),
        // and a huge heartbeat so the frozen cloned feed passes the per-feed age check.
        let config = UpdateTokenConfigParams::default()
            .update_price_feed(&PriceProviderKind::Pyth, feed(FEEDS[i]), None)?
            .with_expected_provider(PriceProviderKind::Pyth)
            .with_heartbeat_duration(HUGE_HEARTBEAT)
            .with_precision(3);
        bundle.push(keeper.insert_synthetic_token_config(
            store,
            &token_map,
            &format!("LIMIT{i}"),
            idx,
            6,
            config,
            true,
            true,
        ))?;
    }
    bundle.build()?.send_all(false).await.map_err(|(_, err)| err)?;
    tracing::info!("created {N_MAX} synthetic index tokens (Pyth push feeds)");

    // ---- 2. Create N_MAX markets [LIMITi / fBTC / USDG]. ----
    let mut market_tokens = Vec::with_capacity(N_MAX);
    let mut bundle = keeper.bundle();
    for (i, idx) in index_tokens.iter().enumerate() {
        let (rpc, market_token) = keeper
            .create_market(
                store,
                &format!("LIMIT{i}/USD[fBTC-USDG]"),
                idx,
                &fbtc,
                &usdg,
                true,
                Some(&token_map),
            )
            .await?;
        bundle.push(rpc)?;
        market_tokens.push(market_token);
    }
    let target = market_tokens[0];
    bundle
        .push(keeper.update_market_config_by_key(
            store,
            &target,
            MarketConfigKey::MaxPoolValueForDepositForLongToken,
            &(10_000_000u128 * MARKET_USD_UNIT),
        )?)?
        .push(keeper.update_market_config_by_key(
            store,
            &target,
            MarketConfigKey::MaxPoolValueForDepositForShortToken,
            &(10_000_000u128 * MARKET_USD_UNIT),
        )?)?
        .push(keeper.update_market_config_by_key(
            store,
            &target,
            MarketConfigKey::MaxPoolAmountForLongToken,
            &1_000_000_000_000_000_000u128,
        )?)?
        .push(keeper.update_market_config_by_key(
            store,
            &target,
            MarketConfigKey::MaxPoolAmountForShortToken,
            &1_000_000_000_000_000_000u128,
        )?)?
        .push(keeper.toggle_gt_minting(store, &target, true))?;
    bundle.build()?.send_all(false).await.map_err(|(_, err)| err)?;
    tracing::info!("created {N_MAX} markets");

    // ---- 3. Static feed map (feed_id -> sponsored push account) + ALT. ----
    let mut feed_map: HashMap<Pubkey, Pubkey> = HashMap::new();
    for hex in &FEEDS[..N_MAX] {
        let fid = feed(hex);
        feed_map.insert(fid, sponsored_feed(&fid));
    }
    feed_map.insert(fbtc_feed, sponsored_feed(&fbtc_feed)); // long token
    feed_map.insert(usdg_feed, sponsored_feed(&usdg_feed)); // short token

    let glv_token = keeper.find_glv_token_address(store, GLV_INDEX);
    let glv = keeper.find_glv_address(&glv_token);

    let (rpc, alt_key) = keeper.create_alt().await?;
    rpc.send_without_preflight().await?;

    let mut alt_addresses = vec![glv, glv_token];
    for mt in &market_tokens {
        alt_addresses.push(keeper.find_market_address(store, mt));
        alt_addresses.push(*mt);
        alt_addresses.push(
            anchor_spl::associated_token::get_associated_token_address_with_program_id(
                &glv,
                mt,
                &anchor_spl::token::ID,
            ),
        );
    }
    // The sponsored push feed accounts — the whole point: ALT-compressible.
    alt_addresses.extend(feed_map.values().copied());

    keeper
        .extend_alt(&alt_key, alt_addresses.clone(), None)?
        .build()?
        .send_all(false)
        .await
        .map_err(|(_, err)| err)?;
    let limit_alt = AddressLookupTableAccount {
        key: alt_key,
        addresses: alt_addresses,
    };
    tracing::info!(%alt_key, "created limit ALT (markets + feeds)");

    // ---- 4. Init GLV with the target market, then grow silently to START. ----
    let (rpc, glv_token2) = keeper.initialize_glv(store, GLV_INDEX, [target])?;
    assert_eq!(glv_token, glv_token2);
    rpc.send_without_preflight().await?;
    keeper
        .toggle_glv_market_flag(
            store,
            &glv_token,
            &target,
            GlvMarketFlag::IsDepositAllowed,
            true,
        )
        .send_without_preflight()
        .await?;
    for market_token in &market_tokens[1..START] {
        keeper
            .insert_glv_market(store, &glv_token, market_token, None)
            .send_without_preflight()
            .await?;
    }
    tracing::info!(%glv_token, markets = START, "initialized limit GLV");

    // ---- 5. Grow one market at a time; execute a deposit (push feeds, no pull). ----
    let long_amount = 1_000u64;
    let mut last_ok: Option<usize> = None;
    let mut first_fail: Option<(usize, String)> = None;

    for n in START..=N_MAX {
        deployment
            .mint_or_transfer_to_user("fBTC", Deployment::DEFAULT_USER, long_amount + 100)
            .await?;

        let (rpc, deposit) = user
            .create_glv_deposit(store, &glv_token, &target)
            .long_token_deposit(long_amount, None, None)
            .build_with_address()
            .await?;
        rpc.send_without_preflight().await?;

        // Build the execute directly with the static push-feed map (no Hermes).
        let mut execute = keeper.execute_glv_deposit(oracle, &deposit, false);
        execute.add_alt(deployment.common_alt().clone());
        execute.add_alt(limit_alt.clone());
        execute.process_feeds(PriceProviderKind::Pyth, feed_map.clone())?;

        let result: Result<(), String> = match execute.build().await {
            Ok(bundle) => match bundle.build() {
                Ok(built) => built
                    .send_all(false)
                    .await
                    .map(|_| ())
                    .map_err(|(_, err)| err.to_string()),
                Err(err) => Err(format!("bundle build: {err}")),
            },
            Err(err) => Err(format!("assemble: {err}")),
        };

        match result {
            Ok(()) => {
                tracing::info!(markets = n, "GLV deposit execute OK");
                last_ok = Some(n);
            }
            Err(msg) => {
                tracing::error!(markets = n, %msg, "GLV deposit execute FAILED");
                first_fail = Some((n, msg));
                let _ = user
                    .close_glv_deposit(&deposit)
                    .build()
                    .await?
                    .send_without_preflight()
                    .await;
                break;
            }
        }

        if n < N_MAX {
            keeper
                .insert_glv_market(store, &glv_token, &market_tokens[n], None)
                .send_without_preflight()
                .await?;
        }
    }

    println!("\n=== GLV deposit market-count limit (push-feed / mainnet shape) ===");
    println!("largest market count that executed OK: {last_ok:?}");
    match &first_fail {
        Some((n, msg)) => println!("first market count that FAILED: {n}\n  error: {msg}"),
        None => println!("no failure observed up to N_MAX = {N_MAX}"),
    }
    println!("=================================================================\n");

    Ok(())
}
