//! The fast checks of fresh quotes and active addresses, and their RPC budget.

use super::*;

#[tokio::test]
async fn fresh_quotes_use_the_entire_validity_window_and_skip_empty_rpc() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let now = time(2_000_000_000);
        let fresh = address(d, 100).await?;
        let expired = address(d, 100).await?;
        let complete = address(d, 100).await?;
        let old = address(d, 100).await?;
        let future = address(d, 100).await?;
        db::insert_deposit(pool, &provisional(transfer(&complete, 150), &complete)).await?;
        let consumed_by: Uuid = sql::value_for(
            pool,
            "SELECT id FROM deposits WHERE address_id=$1",
            complete.id,
        )
        .await?;
        // All unexpired open quotes qualify, irrespective of their creation time.
        sql::execute_for(pool, "UPDATE quotes SET created_at=$1", now).await?;
        for (a, created, expires, status) in [
            (
                &fresh,
                now - Duration::minutes(15),
                now + Duration::minutes(1),
                "open",
            ),
            (&expired, now, now, "open"),
            (&complete, now, now + Duration::minutes(1), "consumed"),
            (
                &old,
                now - Duration::minutes(15) - Duration::microseconds(1),
                now + Duration::minutes(1),
                "open",
            ),
            (
                &future,
                now + Duration::microseconds(1),
                now + Duration::minutes(1),
                "open",
            ),
        ] {
            sqlx::query(
                "UPDATE quotes SET created_at=$1,expires_at=$2,status=$3,consumed_by=CASE WHEN \
                $3='consumed' THEN $5::uuid ELSE NULL END,closed_at=CASE WHEN $3='open' THEN \
                NULL ELSE $1 END WHERE address_id=$4",
            )
            .bind(created)
            .bind(expires)
            .bind(status)
            .bind(a.id)
            .bind(consumed_by)
            .execute(pool)
            .await?;
        }
        let (page, more) = db::fresh_quote_address_page(pool, 1, None, now).await?;
        ensure!(
            !more
                && page.iter().map(|a| a.id).collect::<BTreeSet<_>>()
                    == BTreeSet::from([fresh.id, old.id, future.id])
        );
        ensure!(
            db::fresh_quote_address_page(pool, 8453, None, now)
                .await?
                .0
                .is_empty()
        );
        sql::execute_for(
            pool,
            "UPDATE quotes SET status='cancelled',closed_at=$1,consumed_by=NULL",
            now,
        )
        .await?;
        let read = Reader::new(200);
        let config = scanner::ScanConfig {
            fresh_quote_rounds_per_day: 1,
            ..Default::default()
        };
        ensure!(matches!(
            scanner::fresh_quote_once_at(
                pool,
                &read,
                &chain(),
                config,
                scanner::FreshPace::Minute,
                now
            )
            .await?,
            scanner::FreshQuoteRound::Empty
        ));
        ensure!(read.finalized_reads() == 0 && read.log_requests() == 0);
        ensure!(sql::count(pool, "SELECT count(*) FROM daily_budgets").await? == 0);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn fresh_budget_survives_restart_falls_back_and_keeps_dual_evidence_required() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        // Use a current but fixed logical clock: normal discovery uses Utc::now, while all
        // fresh admission/rollover timestamps below are explicitly anchored to this instant.
        let now = Utc::now();
        let fresh = address(d, 100).await?;
        let other_hot = address(d, 100).await?;
        sqlx::query(
            "UPDATE quotes SET created_at=$1,expires_at=$2,status='open',closed_at=NULL \
            WHERE address_id=$3",
        )
        .bind(now)
        .bind(now + Duration::minutes(15))
        .bind(fresh.id)
        .execute(pool)
        .await?;
        let (mut read, mut verify) = initialized(pool, 200).await?;
        let chain = chain_at_depth(2);
        read.logs.push(transfer(&fresh, 150));
        let mut other = transfer(&other_hot, 160);
        other.tx_hash = B256::repeat_byte(0xcc);
        read.logs.push(other);
        let before = db::get_confirmed_cursor(pool, 1).await?;
        let config = scanner::ScanConfig {
            fresh_quote_rounds_per_day: 1,
            ..Default::default()
        };
        let scanner::FreshQuoteRound::Scanned(commit) = scanner::fresh_quote_once_at(
            pool,
            &read,
            &chain,
            config,
            scanner::FreshPace::Minute,
            now,
        )
        .await?
        else {
            anyhow::bail!("missing fresh scan")
        };
        ensure!(commit.inserted == 1);
        ensure!(
            db::get_confirmed_cursor(pool, 1).await? == before,
            "fresh subset skipped normal recipients"
        );
        let provisional = only_state(pool).await?;
        ensure!(
            provisional == ("detected".into(), false),
            "single-source discovery bypassed dual confirmation"
        );
        ensure!(marker(d, fresh.id).await?.is_none());
        let requests = read.log_requests();
        let heads = read.finalized_reads();
        // A fresh pool has no process-local scanner state and must still see the spent claim.
        let restarted = topup::db::connect(&d.app_url, "run", 2).await?;
        ensure!(matches!(
            scanner::fresh_quote_once_at(
                &restarted,
                &read,
                &chain,
                config,
                scanner::FreshPace::Minute,
                now
            )
            .await?,
            scanner::FreshQuoteRound::BudgetExhausted
        ));
        restarted.close().await;
        ensure!(read.log_requests() == requests && read.finalized_reads() == heads);
        ensure!(
            scanner::fast_once(pool, &read, &chain, config)
                .await?
                .inserted
                == 1,
            "exhaustion blocked normal hot discovery"
        );
        // Existing coverage proof code must reject disagreement before publishing dual evidence.
        read.receipt = Some(transfer(&fresh, 150));
        verify.receipt = read.receipt.clone();
        verify.receipt.as_mut().unwrap().amount = atomic(999);
        ensure!(
            scanner::coverage_once(pool, &read, &verify, &chain)
                .await
                .is_err()
        );
        ensure!(
            sql::count(
                pool,
                "SELECT count(*) FROM deposits WHERE dual_verified_at IS NOT NULL"
            )
            .await?
                == 0
        );
        verify.receipt = read.receipt.clone();
        // The other provisional transfer is outside this proof round; avoid asking the fixture
        // for two different receipts, while retaining the assertion that normal discovery saw it.
        sql::execute_for(
            pool,
            "UPDATE deposits SET state='reversed' WHERE address_id=$1",
            other_hot.id,
        )
        .await?;
        scanner::coverage_once(pool, &read, &verify, &chain).await?;
        ensure!(
            sql::value_for::<bool, _>(
                pool,
                "SELECT dual_verified_at IS NOT NULL FROM deposits WHERE address_id=$1",
                fresh.id
            )
            .await?
        );
        // A failed round also spends admission, with a distinct persisted UTC-day claim.
        sqlx::query("UPDATE quotes SET created_at=$1,expires_at=$2 WHERE address_id=$3")
            .bind(now + Duration::days(1))
            .bind(now + Duration::days(1) + Duration::minutes(15))
            .bind(fresh.id)
            .execute(pool)
            .await?;
        let tomorrow = now + Duration::days(1);
        read.head = 300;
        read.error = true;
        ensure!(
            scanner::fresh_quote_once_at(
                pool,
                &read,
                &chain,
                config,
                scanner::FreshPace::Minute,
                tomorrow
            )
            .await
            .is_err()
        );
        ensure!(matches!(
            scanner::fresh_quote_once_at(
                pool,
                &read,
                &chain,
                config,
                scanner::FreshPace::Minute,
                tomorrow
            )
            .await?,
            scanner::FreshQuoteRound::BudgetExhausted
        ));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn fast_ticks_spend_half_the_budget_and_leave_the_rest_to_minute_ticks() -> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        use scanner::{FreshPace, FreshQuoteRound};
        let now = Utc::now();
        let fresh = address(d, 100).await?;
        sqlx::query("UPDATE quotes SET created_at=$1,expires_at=$2,status='open',closed_at=NULL")
            .bind(now)
            .bind(now + Duration::minutes(15))
            .execute(pool)
            .await?;
        let read = Reader::new(200);
        scanner::initialize_chain(pool, 1, &read, &Reader::new(200)).await?;
        let config = scanner::ScanConfig {
            fresh_quote_rounds_per_day: 5,
            ..Default::default()
        };
        let routes = chain();
        let round = |pace| scanner::fresh_quote_once_at(pool, &read, &routes, config, pace, now);
        for _ in 0..2 {
            ensure!(matches!(
                round(FreshPace::Fast).await?,
                FreshQuoteRound::Scanned(_)
            ));
        }
        let requests = read.log_requests();
        ensure!(matches!(
            round(FreshPace::Fast).await?,
            FreshQuoteRound::FastBudgetSpent
        ));
        ensure!(read.log_requests() == requests);
        for _ in 0..3 {
            ensure!(matches!(
                round(FreshPace::Minute).await?,
                FreshQuoteRound::Scanned(_)
            ));
        }
        ensure!(matches!(
            round(FreshPace::Minute).await?,
            FreshQuoteRound::BudgetExhausted
        ));
        let used: i32 = sql::value(pool, "SELECT used FROM daily_budgets").await?;
        ensure!(used == 5, "{used} claims for {}", fresh.id);

        // Half spent again. The regular round at 0 s serves that minute; the round started at
        // 15 s returns at 65 s, so its overdue tick runs the minute scan of 60 s.
        sql::execute(pool, "UPDATE daily_budgets SET used=2").await?;
        let start = tokio::time::Instant::now();
        let mut next_minute = start;
        scanner::fresh_pace(&mut next_minute, start);
        for (second, scans) in [
            (15, false),
            (65, true),
            (75, false),
            (105, false),
            (120, true),
        ] {
            let now = start + std::time::Duration::from_secs(second);
            let scanned = matches!(
                round(scanner::fresh_pace(&mut next_minute, now)).await?,
                FreshQuoteRound::Scanned(_)
            );
            ensure!(scanned == scans, "at {second} s");
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn quote_checks_enforce_rolling_limits_spacing_daily_cap_and_restart_without_rpc()
-> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let now = time(2_000_000_000);
        let address = address(d, 100).await?;
        let quote = address.quote_id.context("quote")?;
        sqlx::query("UPDATE quotes SET status='open',closed_at=NULL,expires_at=$1 WHERE id=$2")
            .bind(now + Duration::days(2))
            .bind(quote)
            .execute(pool)
            .await?;
        let (mut read, _) = initialized(pool, 200).await?;
        let chain = chain_at_depth(2);
        let config = scanner::ScanConfig {
            quote_checks_per_day: 100,
            ..Default::default()
        };
        let cursor = db::get_confirmed_cursor(pool, 1).await?;
        read.logs.push(transfer(&address, 150));
        ensure!(
            scanner::check_quote_once_at(pool, &read, &chain, config, quote, now)
                .await?
                .context("check")?
                .inserted
                == 1
        );
        let row = only_state(pool).await?;
        ensure!(
            row == ("detected".into(), false),
            "check bypassed dual confirmation"
        );
        ensure!(db::get_confirmed_cursor(pool, 1).await? == cursor);
        for offset in [14, 15, 29, 30, 45] {
            let heads = read.finalized_reads();
            let admitted = scanner::check_quote_once_at(
                pool,
                &read,
                &chain,
                config,
                quote,
                now + Duration::seconds(offset),
            )
            .await?
            .is_some();
            ensure!(admitted == matches!(offset, 15 | 30));
            if !admitted {
                ensure!(read.finalized_reads() == heads);
            }
        }
        let restarted = topup::db::connect(&d.app_url, "run", 2).await?;
        ensure!(
            scanner::check_quote_once_at(
                &restarted,
                &read,
                &chain,
                config,
                quote,
                now + Duration::seconds(60)
            )
            .await?
            .is_none()
        );
        restarted.close().await;
        // At exactly 24 hours the oldest claim leaves the rolling window, and UTC-day usage is new.
        let tomorrow = now + Duration::days(1);
        let one = scanner::ScanConfig {
            quote_checks_per_day: 1,
            ..config
        };
        ensure!(
            scanner::check_quote_once_at(pool, &read, &chain, one, quote, tomorrow)
                .await?
                .is_some()
        );
        let heads = read.finalized_reads();
        // Rolling slots are available 15 seconds later, but the durable daily cap blocks RPC.
        ensure!(
            scanner::check_quote_once_at(
                pool,
                &read,
                &chain,
                one,
                quote,
                tomorrow + Duration::seconds(15)
            )
            .await?
            .is_none()
        );
        ensure!(read.finalized_reads() == heads);
        sqlx::query("UPDATE quotes SET status='cancelled',closed_at=$1 WHERE id=$2")
            .bind(now)
            .bind(quote)
            .execute(pool)
            .await?;
        ensure!(
            scanner::check_quote_once_at(
                pool,
                &read,
                &chain,
                config,
                quote,
                tomorrow + Duration::days(1)
            )
            .await?
            .is_none()
        );
        ensure!(read.finalized_reads() == heads);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn hot_discovery_uses_any_recent_quote_and_seven_days_of_chain_deposit_activity() -> Result<()>
{
    with_database(async |d| {
        let pool = &d.app_pool;
        let now = Utc::now();
        let quote_cutoff = now - Duration::hours(24);
        let deposit_cutoff = now - Duration::days(7);
        let hot_quote = address(d, 100).await?;
        let cold = address(d, 100).await?;
        let hot_deposit = address(d, 100).await?;
        let old_deposit = address(d, 100).await?;
        sql::execute_for(
            pool,
            "UPDATE quotes SET created_at=$1",
            quote_cutoff - Duration::seconds(1),
        )
        .await?;
        // The cancelled quote fixture qualifies, including at the exact time boundary.
        sqlx::query("UPDATE quotes SET created_at=$1 WHERE address_id=$2")
            .bind(quote_cutoff)
            .bind(hot_quote.id)
            .execute(pool)
            .await?;
        for (a, block_time) in [
            (&hot_deposit, deposit_cutoff),
            (&old_deposit, deposit_cutoff - Duration::seconds(1)),
        ] {
            let mut log = transfer(a, 150);
            log.tx_hash = B256::from_slice(a.id.as_bytes().repeat(2).as_slice());
            log.block_time = block_time;
            db::insert_deposit(pool, &provisional(log, a)).await?;
        }
        let (page, more) =
            db::hot_address_page(pool, 1, None, quote_cutoff, deposit_cutoff).await?;
        let ids: BTreeSet<_> = page.iter().map(|a| a.id).collect();
        ensure!(ids == BTreeSet::from([hot_quote.id, hot_deposit.id]) && !more);
        // Ingestion happened today for both deposits; only the recent chain timestamp qualifies.
        let later = db::hot_address_page(
            pool,
            1,
            None,
            quote_cutoff,
            deposit_cutoff + Duration::microseconds(1),
        )
        .await?
        .0;
        ensure!(later.iter().all(|a| a.id != hot_deposit.id));
        // A new quote on the same address is visible immediately without a cache refresh.
        sqlx::query(
            "INSERT INTO quotes(id,account_id,livemode,customer_id,route,amount_atomic,\
                price_scaled,credit_minor,expires_at,status,closed_at,route_version,\
                settings_revision_id,terms,address_id,window_start) SELECT $1,account_id,\
                livemode,customer_id,route,amount_atomic,price_scaled,credit_minor,expires_at,\
                status,closed_at,route_version,settings_revision_id,terms,address_id,\
                window_start FROM quotes WHERE address_id=$2",
        )
        .bind(Uuid::new_v4())
        .bind(cold.id)
        .execute(pool)
        .await?;
        let page = db::hot_address_page(pool, 1, None, quote_cutoff, deposit_cutoff)
            .await?
            .0;
        ensure!(page.iter().any(|a| a.id == cold.id));
        let mut read = Reader::new(200);
        read.logs.push(transfer(&cold, 150));
        scanner::initialize_chain(pool, 1, &read, &read).await?;
        let chain = chain_at_depth(2);
        ensure!(
            scanner::fast_once(pool, &read, &chain, Default::default())
                .await?
                .inserted
                == 1
        );
        ensure!(
            read.requests
                .lock()
                .unwrap()
                .iter()
                .all(|(recipients, _, _)| !recipients.contains(&old_deposit.address))
        );
        ensure!(
            marker(d, cold.id).await?.is_none(),
            "fast discovery published negative evidence"
        );
        let mut wider_read = Reader::new(300);
        let mut log = transfer(&old_deposit, 250);
        log.tx_hash = B256::repeat_byte(0xbb);
        wider_read.logs.push(log);
        let config = scanner::ScanConfig {
            quote_window_hours: 48,
            ..Default::default()
        };
        ensure!(
            scanner::fast_once(pool, &wider_read, &chain, config)
                .await?
                .inserted
                == 1
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn hot_discovery_pages_are_bounded_and_a_failed_page_does_not_advance_the_cursor()
-> Result<()> {
    with_database(async |d| {
        let pool = &d.app_pool;
        let cold = address(d, 100).await?;
        sql::execute(pool, "UPDATE quotes SET created_at=now()-interval '2 days'").await?;
        let customer_id = sql::value_for(
            pool,
            "SELECT customer_id FROM quotes WHERE address_id=$1",
            cold.id,
        )
        .await?;
        for i in 1..=1001_u64 {
            seed::insert_address(
                pool,
                &NewAddress {
                    salt: B256::from(U256::from(i)),
                    address: Address::from_word(U256::from(i).into()),
                    ..NewAddress::of(customer_id, 0)
                },
            )
            .await?;
        }
        let last: String = sql::value_for(
            pool,
            "SELECT address FROM addresses WHERE id<>$1 ORDER BY id DESC LIMIT 1",
            cold.id,
        )
        .await?;
        let mut read = Reader::new(200);
        scanner::initialize_chain(pool, 1, &read, &read).await?;
        let first: Uuid = sql::value_for(
            pool,
            "SELECT id FROM addresses WHERE id<>$1 ORDER BY id LIMIT 1",
            cold.id,
        )
        .await?;
        let first = db::get_address(pool, first)
            .await?
            .context("first hot address")?;
        read.logs.push(transfer(&first, 150));
        db::commit_head_scan(
            pool,
            1,
            100,
            200,
            &[db::NewPendingTransfer {
                chain_id: 1,
                tx_hash: B256::repeat_byte(0xbb),
                receipt_log_index: 0,
                log_index: 0,
                block_number: 200,
                block_hash: hash(200),
                block_time: time(200),
                address_id: cold.id,
                asset_contract: route().asset.contract,
                from_address: Address::repeat_byte(0x44),
                amount_atomic: atomic(1000),
            }],
        )
        .await?;
        read.fail_recipient = Some(last.parse()?);
        let chain = chain_at_depth(2);
        ensure!(
            scanner::fast_once(pool, &read, &chain, Default::default())
                .await
                .is_err()
        );
        ensure!(db::get_confirmed_cursor(pool, 1).await?.is_none());
        let count = deposits(pool).await?;
        ensure!(
            count == 1,
            "the completed page did not record its candidate"
        );
        read.requests.lock().unwrap().clear();
        read.fail_recipient = None;
        scanner::fast_once(pool, &read, &chain, Default::default()).await?;
        {
            let requests = read.requests.lock().unwrap();
            ensure!(requests.len() == 2 && requests[0].0.len() == 1000 && requests[1].0.len() == 1);
            ensure!(
                requests
                    .iter()
                    .all(|(recipients, _, _)| !recipients.contains(&cold.address))
            );
        }
        ensure!(db::get_confirmed_cursor(pool, 1).await? == Some(199));
        let pending: i64 = sql::value_for(
            pool,
            "SELECT count(*) FROM pending_transfers WHERE address_id=$1",
            cold.id,
        )
        .await?;
        ensure!(
            pending == 1,
            "hot discovery removed an unqueried cold pending view"
        );
        ensure!(
            deposits(pool).await? == 1,
            "retry duplicated the committed page candidate"
        );
        Ok(())
    })
    .await
}
