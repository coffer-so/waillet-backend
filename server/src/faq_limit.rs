//! Admission for the anonymous Coffer FAQ. No wallet or provider state is involved.
use crate::{auth::Store, Failure, Result};
use std::net::IpAddr;

// One timestamp after the lock wait. Count live events rather than wallets.
// Each exhausted quota contributes its next expiry. Round the maximum up once.
const ADMIT:&str = "
    WITH instant AS MATERIALIZED (
        SELECT clock_timestamp() AS ts, sha256($1) AS peer
    ), expired AS (
        DELETE FROM faq_events AS e USING instant
        WHERE e.admitted_at <= instant.ts - interval '1 hour'
    ), peer_window AS (
        SELECT max(admitted_at) + interval '5 seconds' AS cooldown,
          CASE WHEN count(*) >= 60 THEN min(admitted_at) + interval '1 hour' END AS hourly
        FROM faq_events,instant
        WHERE ip_hash = peer AND admitted_at > ts - interval '1 hour'
    ), global_window AS (
        SELECT CASE WHEN count(*) >= 50 THEN min(admitted_at) + interval '60 seconds' END AS global_reset
        FROM faq_events,instant WHERE admitted_at > ts - interval '60 seconds'
    ), decision AS MATERIALIZED (
        SELECT peer,ts,ceil(extract(epoch FROM
            greatest(ts,cooldown,hourly,global_reset) - ts))::integer AS wait_seconds
        FROM instant,peer_window,global_window
    ), granted AS (
        INSERT INTO faq_events (ip_hash, admitted_at)
        SELECT peer, ts FROM decision WHERE wait_seconds = 0
    )
    SELECT wait_seconds FROM decision";

impl Store {
    pub(crate) async fn admit_faq(&self, ip: IpAddr) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        // A separate statement takes a fresh snapshot after the previous writer commits.
        sqlx::query("LOCK TABLE faq_events IN EXCLUSIVE MODE")
            .execute(&mut *tx)
            .await?;
        let wait = sqlx::query_scalar::<_, i32>(ADMIT)
            .bind(ip.to_canonical().to_string().as_bytes())
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        if wait > 0 {
            Err(Failure::Retry(wait as u32))
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::{postgres::PgConnectOptions, PgPool};
    use std::sync::Arc;
    use tokio::{sync::Barrier, task::JoinSet};

    // Each test has a separate search_path so the 50-slot race cannot affect
    // other tests issuing FAQ requests to this disposable database.
    async fn database() -> PgConnectOptions {
        let url = std::env::var("CWALLET_TEST_DATABASE_URL").expect("Use server/check.sh");
        let schema = format!("faq_{}", uuid::Uuid::new_v4().simple());
        let pool = PgPool::connect(&url).await.unwrap();
        sqlx::query(&format!("CREATE SCHEMA {schema}"))
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
        let config = url
            .parse::<PgConnectOptions>()
            .unwrap()
            .options([("search_path", schema)]);
        let pool = PgPool::connect_with(config.clone()).await.unwrap();
        sqlx::raw_sql(include_str!("../schema.sql"))
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
        config
    }

    async fn store(options: &PgConnectOptions) -> Store {
        Store {
            pool: PgPool::connect_with(options.clone()).await.unwrap(),
            key: vec![],
            demo: false,
        }
    }

    fn ip(i: u8) -> IpAddr {
        [192, 0, 2, i].into()
    }

    async fn race(stores: &[Arc<Store>; 2], ips: Vec<IpAddr>) -> usize {
        let gate = Arc::new(Barrier::new(ips.len()));
        let mut tasks = JoinSet::new();
        for (i, addr) in ips.into_iter().enumerate() {
            let client = stores[i % 2].clone();
            let start = gate.clone();
            tasks.spawn(async move {
                start.wait().await;
                client.admit_faq(addr).await
            });
        }
        let mut accepted = 0;
        while let Some(task) = tasks.join_next().await {
            match task.unwrap() {
                Ok(()) => accepted += 1,
                Err(Failure::Retry(_)) => {}
                other => panic!("unexpected admission {other:?}"),
            }
        }
        accepted
    }

    #[tokio::test]
    async fn independent_workers_share_one_rolling_quota_across_restarts() {
        let db = database().await;
        let stores = [Arc::new(store(&db).await), Arc::new(store(&db).await)];
        assert_eq!(race(&stores, vec![ip(1); 16]).await, 1);
        assert!(matches!(
            stores[1]
                .admit_faq("::ffff:192.0.2.1".parse().unwrap())
                .await,
            Err(Failure::Retry(_))
        ));
        for addr in ["2001:db8::1", "2001:db8::2"] {
            stores[0].admit_faq(addr.parse().unwrap()).await.unwrap();
        }
        assert_eq!(race(&stores, (2..=81).map(ip).collect()).await, 47);
        for client in stores {
            client.pool.close().await;
        }
        let restarted = store(&db).await;
        assert!(matches!(
            restarted.admit_faq(ip(82)).await,
            Err(Failure::Retry(_))
        ));
        let population = || {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM faq_events")
                .fetch_one(&restarted.pool)
        };
        assert_eq!(population().await.unwrap(), 50);
        sqlx::query("UPDATE faq_events SET admitted_at=now()-interval '60 seconds' WHERE ip_hash=sha256($1)")
            .bind(ip(1).to_string().as_bytes()).execute(&restarted.pool).await.unwrap();
        restarted.admit_faq(ip(82)).await.unwrap();
        assert_eq!(population().await.unwrap(), 51);
        assert!(matches!(
            restarted.admit_faq(ip(83)).await,
            Err(Failure::Retry(_))
        ));
        sqlx::query("UPDATE faq_events SET admitted_at=now()-interval '1 hour'")
            .execute(&restarted.pool)
            .await
            .unwrap();
        restarted.prune().await.unwrap();
        assert_eq!(population().await.unwrap(), 0);
        restarted.pool.close().await;
        assert!(matches!(
            restarted.admit_faq(ip(82)).await,
            Err(Failure::Unavailable)
        ));
    }

    #[tokio::test]
    async fn exact_windows_return_the_longest_remaining_wait_and_do_not_extend_on_denial() {
        let client = store(&database().await).await;
        let query = ADMIT.replace(
            "clock_timestamp()",
            "(timestamptz '2030-01-01 10:00:30+00' + $2::bigint * interval '1 microsecond')",
        );
        let wait = |n: u8, t: i64| {
            let sql = &query;
            let pool = &client.pool;
            async move {
                sqlx::query_scalar::<_, i32>(sql)
                    .bind(ip(n).to_string().into_bytes())
                    .bind(t)
                    .fetch_one(pool)
                    .await
                    .unwrap()
            }
        };
        assert_eq!(wait(1, 0).await, 0);
        assert_eq!(wait(1, 1).await, 5);
        assert_eq!(wait(1, 2_000_000).await, 3);
        assert_eq!(wait(1, 4_999_999).await, 1);
        assert_eq!(wait(1, 5_000_000).await, 0);
        for i in 2..=49 {
            assert_eq!(wait(i, 6_000_000).await, 0);
        }
        assert_eq!(wait(1, 7_000_000).await, 53);
        assert_eq!(wait(50, 59_999_999).await, 1);
        assert_eq!(wait(1, 60_000_000).await, 0);
        assert_eq!(wait(2, 60_000_000).await, 5);
        for i in 1..=57 {
            assert_eq!(wait(1, 60_000_000 + i * 5_000_000).await, 0);
        }
        assert_eq!(wait(1, 345_000_001).await, 3255);
        assert_eq!(wait(1, 3_599_999_999).await, 1);
        assert_eq!(wait(1, 3_600_000_000).await, 0);
        assert_eq!(wait(1, 3_605_000_000).await, 0);
        assert_eq!(wait(1, 3_605_000_001).await, 55);
        assert_eq!(wait(2, 3_605_000_001).await, 0);
    }

    #[tokio::test]
    async fn prior_release_migrates_once() {
        let client = store(&database().await).await;
        sqlx::query(
            "CREATE TABLE faq_admissions(ip_hash bytea primary key, admitted_at timestamptz)",
        )
        .execute(&client.pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO faq_admissions VALUES (sha256($1),now())")
            .bind(ip(1).to_string().as_bytes())
            .execute(&client.pool)
            .await
            .unwrap();
        for _ in 0..2 {
            sqlx::raw_sql(include_str!("../schema.sql"))
                .execute(&client.pool)
                .await
                .unwrap();
        }
        assert!(matches!(
            client.admit_faq(ip(1)).await,
            Err(Failure::Retry(1..=5))
        ));
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM faq_events")
                .fetch_one(&client.pool)
                .await
                .unwrap(),
            1
        );
    }
}
