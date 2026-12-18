//! Admission for the anonymous Coffer FAQ. No wallet or provider state is involved.
use crate::{auth::Store, Failure, Result};
use std::net::IpAddr;

// One timestamp after the lock wait. The DELETE and INSERT share a snapshot:
// count only live rows and let the upsert alone handle the caller's prior row.
const ADMIT: &str = "
    WITH instant AS MATERIALIZED (
        SELECT clock_timestamp() AS ts, sha256($1) AS peer
    ), expired AS (
        DELETE FROM faq_admissions AS a USING instant
        WHERE a.admitted_at <= instant.ts - interval '60 seconds'
          AND a.ip_hash <> instant.peer
    )
    INSERT INTO faq_admissions AS a (ip_hash, admitted_at)
    SELECT peer, ts FROM instant
    WHERE (SELECT count(*) FROM faq_admissions
           WHERE admitted_at > instant.ts - interval '60 seconds') < 50
    ON CONFLICT (ip_hash) DO UPDATE SET admitted_at = excluded.admitted_at
    WHERE a.admitted_at <= excluded.admitted_at - interval '60 seconds'";

impl Store {
    pub(crate) async fn admit_faq(&self, ip: IpAddr) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        // A separate statement ensures the next snapshot includes the last
        // worker's commit. Release the lock before any MCP or inference traffic.
        sqlx::query("LOCK TABLE faq_admissions IN EXCLUSIVE MODE")
            .execute(&mut *tx)
            .await?;
        let admitted = sqlx::query(ADMIT)
            .bind(ip.to_canonical().to_string().as_bytes())
            .execute(&mut *tx)
            .await?
            .rows_affected();
        tx.commit().await?;
        if admitted == 1 {
            Ok(())
        } else {
            Err(Failure::Busy)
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
                Err(Failure::Busy) => {}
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
            Err(Failure::Busy)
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
            Err(Failure::Busy)
        ));
        let population = || {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM faq_admissions")
                .fetch_one(&restarted.pool)
        };
        assert_eq!(population().await.unwrap(), 50);
        sqlx::query("UPDATE faq_admissions SET admitted_at = now() - interval '60 seconds' WHERE ip_hash=sha256($1)")
            .bind(ip(1).to_string().as_bytes())
            .execute(&restarted.pool).await.unwrap();
        assert!(matches!(
            restarted.admit_faq("2001:db8::1".parse().unwrap()).await,
            Err(Failure::Busy)
        ));
        restarted.admit_faq(ip(82)).await.unwrap();
        assert_eq!(population().await.unwrap(), 50);
        assert!(matches!(
            restarted.admit_faq(ip(83)).await,
            Err(Failure::Busy)
        ));
        sqlx::query("UPDATE faq_admissions SET admitted_at = now() - interval '60 seconds'")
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
    async fn both_windows_expire_at_sixty_seconds_and_denials_do_not_extend_them() {
        let client = store(&database().await).await;
        // Replace only the wall clock in the production query.
        let query = ADMIT.replace(
            "clock_timestamp()",
            "(timestamptz '2026-01-01 10:00:30+00' + $2::bigint * interval '1 microsecond')",
        );
        let admit = |n: u8, micros: i64| {
            let sql = &query;
            let pool = &client.pool;
            async move {
                sqlx::query(sql)
                    .bind(ip(n).to_string().into_bytes())
                    .bind(micros)
                    .execute(pool)
                    .await
                    .unwrap()
                    .rows_affected()
            }
        };
        assert_eq!(admit(1, 0).await, 1);
        assert_eq!(admit(1, 30_000_000).await, 0);
        for n in 2..=50 {
            assert_eq!(admit(n, 40_000_000).await, 1);
        }
        assert_eq!(admit(51, 59_999_999).await, 0);
        assert_eq!(admit(1, 59_999_999).await, 0);
        assert_eq!(admit(1, 60_000_000).await, 1);
        assert_eq!(admit(51, 99_999_999).await, 0);
        assert_eq!(admit(51, 100_000_000).await, 1);
        assert_eq!(admit(1, 119_999_999).await, 0);
        assert_eq!(admit(1, 120_000_000).await, 1);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM faq_admissions")
                .fetch_one(&client.pool)
                .await
                .unwrap(),
            2
        );
    }
}
