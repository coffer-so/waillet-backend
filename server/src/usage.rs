use crate::{model::Wire, Failure, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    /// Calls awaiting usage or missing a reliable measurement.
    pub unknown: u64,
    pub calls: u64,
    /// Measured input and output across all UTC days.
    pub lifetime: u64,
    pub limit: u64,
    pub reserved: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tier {
    Faq,
    Guest,
    Enrolled,
}

#[derive(Clone)]
pub(crate) struct Meter {
    pool: PgPool,
    limit: i64,
    tier: Tier,
}

// Consuming this handle allows settlement only once. Dropping it leaves the
// durable reservation in place, including on cancellation or process exit.
pub(crate) struct Reservation {
    pool: PgPool,
    day: i32,
    maximum: i64,
    tier: Tier,
}

impl Meter {
    pub(crate) fn new(pool: PgPool, limit: u64) -> Self {
        Self {
            pool,
            limit: i64::try_from(limit).unwrap_or(i64::MAX),
            tier: Tier::Guest,
        }
    }

    pub(crate) fn for_faq(&self) -> Self {
        Self {
            tier: Tier::Faq,
            ..self.clone()
        }
    }

    pub(crate) fn for_wallet(&self, enrolled: bool) -> Self {
        Self {
            tier: if enrolled {
                Tier::Enrolled
            } else {
                Tier::Guest
            },
            ..self.clone()
        }
    }

    fn share(&self, percent: i64) -> i64 {
        (i128::from(self.limit) * i128::from(percent) / 100) as i64
    }

    pub(crate) async fn snapshot(&self) -> Result<Usage> {
        let (input, output, unknown, calls, reserved, lifetime): (i64, i64, i64, i64, i64, String) =
            sqlx::query_as(
                "WITH history AS (
                    SELECT COALESCE(SUM(input_tokens) + SUM(output_tokens), 0)::text AS lifetime
                    FROM model_usage
                )
                SELECT COALESCE(input_tokens, 0), COALESCE(output_tokens, 0),
                       COALESCE(unknown_calls, 0), COALESCE(calls, 0),
                       COALESCE(reserved_tokens, 0), lifetime
                FROM history LEFT JOIN model_usage
                    ON day = (CURRENT_TIMESTAMP AT TIME ZONE 'UTC')::date",
            )
            .fetch_one(&self.pool)
            .await?;
        Ok(Usage {
            input: input as u64,
            output: output as u64,
            unknown: unknown as u64,
            calls: calls as u64,
            lifetime: lifetime.parse().map_err(|_| Failure::Unavailable)?,
            limit: self.limit as u64,
            reserved: reserved as u64,
        })
    }

    pub(crate) async fn reserve(&self, maximum: u64) -> Result<Reservation> {
        let maximum = i64::try_from(maximum).map_err(|_| Failure::Busy)?;
        let faq = self.tier == Tier::Faq;
        let guest = self.tier == Tier::Guest;
        // The global ceiling still applies after an upgrade with existing usage.
        // On a fresh day, both open pools combined cannot spend the reserved 25%.
        let ceiling = if faq || guest {
            self.share(75)
        } else {
            self.limit
        };
        let faq_limit = self.share(35);
        let guest_limit = self.share(40);
        if maximum == 0
            || maximum > ceiling
            || (faq && maximum > faq_limit)
            || (guest && maximum > guest_limit)
        {
            return Err(Failure::Busy);
        }
        let day = sqlx::query_scalar(
            "INSERT INTO model_usage AS u
                (day, calls, unknown_calls, reserved_tokens, faq_charged, guest_charged)
             VALUES ((CURRENT_TIMESTAMP AT TIME ZONE 'UTC')::date, 1, 1, $1, $2, $3)
             ON CONFLICT (day) DO UPDATE SET
                 calls = u.calls + 1, unknown_calls = u.unknown_calls + 1,
                 reserved_tokens = u.reserved_tokens + EXCLUDED.reserved_tokens,
                 faq_charged = u.faq_charged + EXCLUDED.faq_charged,
                 guest_charged = u.guest_charged + EXCLUDED.guest_charged
             WHERE u.input_tokens::numeric + u.output_tokens + u.reserved_tokens
                     + EXCLUDED.reserved_tokens <= $4::bigint
               AND (EXCLUDED.faq_charged = 0 OR u.faq_charged::numeric + EXCLUDED.faq_charged <= $5::bigint)
               AND (EXCLUDED.guest_charged = 0 OR u.guest_charged::numeric + EXCLUDED.guest_charged <= $6::bigint)
             RETURNING day - DATE '1970-01-01'",
        )
        .bind(maximum)
        .bind(if faq {maximum} else {0})
        .bind(if guest {maximum} else {0})
        .bind(ceiling)
        .bind(faq_limit)
        .bind(guest_limit)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(Failure::Busy)?;
        Ok(Reservation {
            pool: self.pool.clone(),
            day,
            maximum,
            tier: self.tier,
        })
    }
}

impl Reservation {
    pub(crate) async fn finish(self, wire: Wire, response: Option<&Value>) -> Result<()> {
        let Some((input, output)) = response.and_then(|v| measured(wire, v)) else {
            return Ok(());
        };
        // Account for actual usage even if the provider exceeded the estimate.
        // Settle against the original day when a response crosses midnight.
        let update = sqlx::query(
            "UPDATE model_usage SET
                 input_tokens = input_tokens + $1, output_tokens = output_tokens + $2,
                 unknown_calls = unknown_calls - 1, reserved_tokens = reserved_tokens - $3,
                 faq_charged = faq_charged + CASE WHEN $5 THEN ($1 - $3) + $2 ELSE 0 END,
                 guest_charged = guest_charged + CASE WHEN $6 THEN ($1 - $3) + $2 ELSE 0 END
             WHERE day = DATE '1970-01-01' + $4::integer
                 AND reserved_tokens >= $3 AND unknown_calls > 0",
        )
        .bind(input)
        .bind(output)
        .bind(self.maximum)
        .bind(self.day)
        .bind(self.tier == Tier::Faq)
        .bind(self.tier == Tier::Guest)
        .execute(&self.pool)
        .await?;
        if update.rows_affected() != 1 {
            return Err(Failure::Unavailable);
        }
        Ok(())
    }
}

fn measured(wire: Wire, response: &Value) -> Option<(i64, i64)> {
    let count = |v: &Value| v.as_i64().filter(|n| *n >= 0);
    let usage = &response["usage"];
    match wire {
        Wire::Ollama => Some((
            count(&response["prompt_eval_count"])?,
            count(&response["eval_count"])?,
        )),
        Wire::Messages => {
            // Anthropic reports cache reads and writes outside input_tokens.
            let mut input = count(&usage["input_tokens"])?;
            for field in ["cache_read_input_tokens", "cache_creation_input_tokens"] {
                if let Some(value) = usage.get(field) {
                    input = input.checked_add(count(value)?)?;
                }
            }
            // Some gateways only return the breakdown by cache lifetime.
            if usage.get("cache_creation_input_tokens").is_none() {
                if let Some(breakdown) = usage.get("cache_creation").filter(|v| !v.is_null()) {
                    for tokens in breakdown.as_object()?.values() {
                        input = input.checked_add(count(tokens)?)?;
                    }
                }
            }
            Some((input, count(&usage["output_tokens"])?))
        }
        Wire::OpenAi | Wire::Compatible => {
            // Cached prompts and reasoning are already included in the totals.
            let (input, output) = if usage.get("prompt_tokens").is_some() {
                (
                    count(&usage["prompt_tokens"])?,
                    count(&usage["completion_tokens"])?,
                )
            } else {
                (
                    count(&usage["input_tokens"])?,
                    count(&usage["output_tokens"])?,
                )
            };
            if let Some(total) = usage.get("total_tokens") {
                if count(total)? != input.checked_add(output)? {
                    return None;
                }
            }
            Some((input, output))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use sqlx::postgres::PgConnectOptions;
    use uuid::Uuid;

    #[test]
    fn counts_each_provider_without_double_counting_cache_or_reasoning() {
        let ollama = json!({"prompt_eval_count":17,"eval_count":3});
        let messages = json!({"usage":{
            "input_tokens":10,"output_tokens":3,
            "cache_read_input_tokens":5,"cache_creation_input_tokens":2,
            "cache_creation":{"ephemeral_5m_input_tokens":2}
        }});
        let breakdown = json!({"usage":{
            "input_tokens":10,"output_tokens":3,
            "cache_creation":{"ephemeral_5m_input_tokens":3,"ephemeral_1h_input_tokens":4}
        }});
        let chat = json!({"usage":{
            "prompt_tokens":17,"completion_tokens":3,"total_tokens":20,
            "prompt_tokens_details":{"cached_tokens":5},
            "completion_tokens_details":{"reasoning_tokens":2}
        }});
        let simple = json!({"usage":{"input_tokens":17,"output_tokens":3}});
        for (wire, response) in [
            (Wire::Ollama, &ollama),
            (Wire::Messages, &messages),
            (Wire::Messages, &breakdown),
            (Wire::Messages, &simple),
            (Wire::OpenAi, &chat),
            (Wire::Compatible, &chat),
            (Wire::OpenAi, &simple),
        ] {
            assert_eq!(measured(wire, response), Some((17, 3)));
        }
    }

    #[test]
    fn incomplete_or_invalid_counts_are_unknown() {
        for (wire, body) in [
            (Wire::Ollama, json!({"eval_count": 1})),
            (Wire::OpenAi, json!({"usage":{"total_tokens":3}})),
            (
                Wire::Compatible,
                json!({"usage":{"prompt_tokens":2,"completion_tokens":-1}}),
            ),
            (
                Wire::OpenAi,
                json!({"usage":{"prompt_tokens":2,"completion_tokens":1,"total_tokens":4}}),
            ),
            (
                Wire::Messages,
                json!({"usage":{"input_tokens":1,"output_tokens":2,"cache_read_input_tokens":"3"}}),
            ),
            (
                Wire::Messages,
                json!({"usage":{"input_tokens":i64::MAX,"output_tokens":2,"cache_creation_input_tokens":1}}),
            ),
        ] {
            assert_eq!(measured(wire, &body), None);
        }
    }

    #[tokio::test]
    async fn postgres_serializes_admission_and_retains_unsettled_budget() {
        let url = std::env::var("CWALLET_TEST_DATABASE_URL")
            .expect("Use ./check.sh for the temporary database");
        let admin = PgPool::connect(&url).await.unwrap();
        let schema = format!("meter_{}", Uuid::new_v4().simple());
        sqlx::query(&format!("CREATE SCHEMA {schema}"))
            .execute(&admin)
            .await
            .unwrap();
        let options = url.parse::<PgConnectOptions>().unwrap().options([
            ("search_path", schema.as_str()),
            ("timezone", "Pacific/Kiritimati"),
        ]);
        let pool = PgPool::connect_with(options).await.unwrap();
        sqlx::raw_sql(include_str!("../schema.sql"))
            .execute(&pool)
            .await
            .unwrap();

        let meter = Meter::new(pool.clone(), 100).for_wallet(true);
        assert!(matches!(meter.reserve(0).await, Err(Failure::Busy)));
        assert!(matches!(meter.reserve(101).await, Err(Failure::Busy)));
        assert!(matches!(meter.reserve(u64::MAX).await, Err(Failure::Busy)));
        assert_eq!(
            meter.snapshot().await.unwrap(),
            Usage {
                limit: 100,
                ..Usage::default()
            }
        );
        assert!(matches!(
            meter.for_faq().reserve(76).await,
            Err(Failure::Busy)
        ));
        assert_eq!(Meter::new(pool.clone(), 101).for_faq().share(35), 35);
        let faq = meter.for_faq();
        assert!(matches!(faq.reserve(36).await, Err(Failure::Busy)));
        let (one, two) = tokio::join!(faq.reserve(30), faq.reserve(30));
        let admitted = match (one, two) {
            (Ok(r), Err(Failure::Busy)) | (Err(Failure::Busy), Ok(r)) => r,
            _ => panic!("Only one concurrent request fits"),
        };
        assert_eq!(
            meter.snapshot().await.unwrap(),
            Usage {
                calls: 1,
                unknown: 1,
                reserved: 30,
                limit: 100,
                ..Usage::default()
            }
        );
        let is_utc_day: bool = sqlx::query_scalar(
            "SELECT day = (CURRENT_TIMESTAMP AT TIME ZONE 'UTC')::date FROM model_usage",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(is_utc_day);
        let measured = json!({"prompt_eval_count":12,"eval_count":8});
        admitted
            .finish(Wire::Ollama, Some(&measured))
            .await
            .unwrap();
        drop(meter.reserve(10).await.unwrap());
        meter
            .reserve(20)
            .await
            .unwrap()
            .finish(Wire::OpenAi, None)
            .await
            .unwrap();
        meter
            .reserve(30)
            .await
            .unwrap()
            .finish(Wire::Ollama, Some(&json!({})))
            .await
            .unwrap();

        let restarted = Meter::new(pool.clone(), 100).for_wallet(true);
        assert_eq!(
            restarted.snapshot().await.unwrap(),
            Usage {
                input: 12,
                output: 8,
                lifetime: 20,
                calls: 4,
                unknown: 3,
                limit: 100,
                reserved: 60
            }
        );
        assert!(matches!(
            restarted.for_faq().reserve(1).await,
            Err(Failure::Busy)
        ));
        assert!(matches!(restarted.reserve(21).await, Err(Failure::Busy)));
        let mut late = restarted.reserve(20).await.unwrap();
        assert!(matches!(meter.reserve(1).await, Err(Failure::Busy)));

        // Move the existing day and its pending handle back together.
        sqlx::query("UPDATE model_usage SET day = day - 1")
            .execute(&pool)
            .await
            .unwrap();
        late.day -= 1;
        let today = meter.reserve(100).await.unwrap();
        late.finish(Wire::Ollama, Some(&measured)).await.unwrap();
        assert_eq!(
            meter.snapshot().await.unwrap(),
            Usage {
                lifetime: 40,
                calls: 1,
                unknown: 1,
                reserved: 100,
                limit: 100,
                ..Usage::default()
            }
        );
        let over = json!({"usage":{"prompt_tokens":98,"completion_tokens":6}});
        today.finish(Wire::Compatible, Some(&over)).await.unwrap();
        assert_eq!(
            meter.snapshot().await.unwrap(),
            Usage {
                input: 98,
                output: 6,
                lifetime: 144,
                calls: 1,
                limit: 100,
                ..Usage::default()
            }
        );
        assert!(matches!(meter.reserve(1).await, Err(Failure::Busy)));

        let orphan = Meter::new(pool.clone(), 300)
            .for_wallet(true)
            .reserve(5)
            .await
            .unwrap();
        sqlx::query("DELETE FROM model_usage")
            .execute(&pool)
            .await
            .unwrap();
        assert!(matches!(
            orphan.finish(Wire::Ollama, Some(&measured)).await,
            Err(Failure::Unavailable)
        ));
        pool.close().await;
        assert!(matches!(meter.reserve(1).await, Err(Failure::Unavailable)));
        assert!(matches!(meter.snapshot().await, Err(Failure::Unavailable)));
        sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
            .execute(&admin)
            .await
            .unwrap();
    }
}

#[cfg(test)]
mod protected_tests {
    use super::*;
    use serde_json::json;
    use sqlx::postgres::PgConnectOptions;
    use tokio::task::JoinSet;

    #[tokio::test]
    async fn concurrent_public_calls_cannot_consume_the_enrolled_reserve() {
        let url = std::env::var("CWALLET_TEST_DATABASE_URL").unwrap();
        let admin = PgPool::connect(&url).await.unwrap();
        let schema = format!("protected_{}", uuid::Uuid::new_v4().simple());
        sqlx::query(&format!("CREATE SCHEMA {schema}"))
            .execute(&admin)
            .await
            .unwrap();
        let pool = PgPool::connect_with(
            url.parse::<PgConnectOptions>()
                .unwrap()
                .options([("search_path", schema.as_str())]),
        )
        .await
        .unwrap();
        sqlx::raw_sql(include_str!("../schema.sql"))
            .execute(&pool)
            .await
            .unwrap();
        let mut jobs = JoinSet::new();
        for n in 0..48 {
            let meter = Meter::new(pool.clone(), 1000);
            jobs.spawn(async move {
                let faq = n % 2 == 0;
                let tier = if faq {
                    meter.for_faq()
                } else {
                    meter.for_wallet(false)
                };
                (faq, tier.reserve(50).await)
            });
        }
        let mut counts = [0; 2];
        let mut successful = None;
        while let Some(done) = jobs.join_next().await {
            let (faq, res) = done.unwrap();
            match res {
                Ok(hold) => {
                    counts[usize::from(faq)] += 1;
                    if faq {
                        successful = Some(hold);
                    }
                }
                Err(Failure::Busy) => {}
                _ => panic!("only budget rejections are allowed"),
            }
        }
        assert_eq!(counts, [8, 7]);
        let meter = Meter::new(pool.clone(), 1000);
        assert!(meter.reserve(1).await.is_err());
        assert!(meter.for_faq().reserve(1).await.is_err());
        assert_eq!(meter.snapshot().await.unwrap().reserved, 750);
        successful
            .unwrap()
            .finish(
                Wire::Ollama,
                Some(&json!({"prompt_eval_count":20,"eval_count":10})),
            )
            .await
            .unwrap();
        assert!(meter.for_faq().reserve(21).await.is_err());
        assert!(meter.reserve(1).await.is_err());
        drop(meter.for_faq().reserve(20).await.unwrap());
        drop(meter.for_wallet(true).reserve(250).await.unwrap());
        assert!(meter.for_wallet(true).reserve(1).await.is_err());
        let usage = meter.snapshot().await.unwrap();
        assert_eq!(usage.input + usage.output + usage.reserved, 1000);
        pool.close().await;
        sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
            .execute(&admin)
            .await
            .unwrap();
    }
}
