use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::{Signature, VerifyingKey};
use jsonwebtoken::{decode, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation};
use serde::Serialize;
use sqlx::{types::Json as DbJson, PgPool};
use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};

const AUD: &str = "cwallet-agent";
const ISS: &str = "cwallet";
pub type History = VecDeque<(String, String)>;
pub(super) type Input<T> = std::result::Result<Json<T>, axum::extract::rejection::JsonRejection>;

fn uuid_v4(id: Uuid) -> bool {
    id.get_version_num() == 4 && id.get_variant() == uuid::Variant::RFC4122
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub address: String,
    pub device: Uuid,
}
pub(super) struct ValidIdentity(Identity);

impl Identity {
    pub(super) fn validate(self) -> Result<ValidIdentity> {
        address(&self.address)?;
        if !uuid_v4(self.device) {
            return Err(Failure::Invalid);
        }
        Ok(ValidIdentity(self))
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proof {
    pub address: String,
    pub device: Uuid,
    pub nonce: String,
    pub signature: String,
}

// Parsing is bounded by the request size. Reserve a login slot before performing
// signature verification or accessing the one-use challenge in PostgreSQL.
pub(super) struct ParsedProof {
    proof: Proof,
    nonce: Uuid,
    key: VerifyingKey,
    sig: Signature,
}

impl Proof {
    pub(super) fn parse(self) -> Result<ParsedProof> {
        let pk = address(&self.address)?;
        let nonce = Uuid::parse_str(&self.nonce).map_err(|_| Failure::Unauthorized)?;
        if !uuid_v4(self.device) || !uuid_v4(nonce) || self.nonce != nonce.simple().to_string() {
            return Err(Failure::Unauthorized);
        }
        let key = VerifyingKey::from_bytes(&pk.to_bytes()).map_err(|_| Failure::Unauthorized)?;
        let sig = STANDARD
            .decode(&self.signature)
            .ok()
            .and_then(|b| Signature::from_slice(&b).ok())
            .ok_or(Failure::Unauthorized)?;
        Ok(ParsedProof {
            proof: self,
            nonce,
            key,
            sig,
        })
    }
}
#[derive(Serialize, Deserialize)]
pub struct Claims {
    pub sub: String,
    pub device: Uuid,
    exp: u64,
    aud: String,
    iss: String,
}

pub struct Store {
    pub pool: PgPool,
    pub key: Vec<u8>,
    pub demo: bool,
}
pub struct Chat {
    pub id: Uuid,
    revision: i64,
    pub history: History,
}

impl From<sqlx::Error> for Failure {
    fn from(_: sqlx::Error) -> Self {
        Failure::Unavailable
    }
}

pub fn challenge_text(wallet: &str, device: Uuid, nonce: &str) -> String {
    format!("CWallet login v1\nNetwork: solana:mainnet\nAudience: {AUD}\nAddress: {wallet}\nDevice: {device}\nNonce: {nonce}")
}

// PostgreSQL locks the conflicting wallet row before testing its older timestamp.
// Read the clock after lock waits. Refused requests leave both timestamps intact.
const ADMIT_CHAT: &str = "
    INSERT INTO chat_admissions AS a (wallet_hash, latest_at)
    VALUES (sha256($1), clock_timestamp())
    ON CONFLICT (wallet_hash) DO UPDATE
    SET previous_at = a.latest_at, latest_at = clock_timestamp()
    WHERE a.previous_at IS NULL OR a.previous_at <= clock_timestamp() - interval '60 seconds'";

const ADMIT_DEMO: &str = "
    INSERT INTO chat_admissions AS a (wallet_hash, latest_at)
    VALUES (sha256($1), clock_timestamp())
    ON CONFLICT (wallet_hash) DO UPDATE
    SET previous_at = a.latest_at, latest_at = clock_timestamp()
    WHERE a.latest_at <= clock_timestamp() - interval '2 seconds'";

impl Store {
    pub async fn prune(&self) -> Result<()> {
        sqlx::query("DELETE FROM challenges WHERE expires_at <= now()")
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM chats WHERE expires_at <= now()")
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM chat_admissions WHERE latest_at <= now() - interval '60 seconds'")
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM inference_clients WHERE expires_at <= now()")
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM faq_events WHERE admitted_at <= now() - interval '1 hour'")
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub(super) async fn load_turn(&self, c: &Claims, id: Uuid) -> Result<(Chat, bool)> {
        // Read a live session and the operator grant together. A stale turn
        // cannot create a chat, refresh its TTL or claim a different signer.
        let (revision, DbJson(history), enrolled) =
            sqlx::query_as::<_, (i64, DbJson<History>, bool)>(
                "SELECT revision, history, EXISTS (
                SELECT 1 FROM inference_clients WHERE wallet_hash=sha256($4)
                AND expires_at > clock_timestamp()
             ) FROM chats
             WHERE address=$1 AND device=$2 AND session=$3 AND expires_at>now()",
            )
            .bind(&c.sub)
            .bind(c.device)
            .bind(id)
            .bind(c.sub.as_bytes())
            .fetch_optional(&self.pool)
            .await?
            .ok_or(Failure::Conflict)?;
        Ok((
            Chat {
                id,
                revision,
                history,
            },
            enrolled,
        ))
    }

    pub(super) async fn begin_chat(
        &self,
        address: &str,
    ) -> Result<sqlx::Transaction<'static, sqlx::Postgres>> {
        let mut tx = self.pool.begin().await?;
        let result = sqlx::query(if self.demo { ADMIT_DEMO } else { ADMIT_CHAT })
            .bind(address.as_bytes())
            .execute(&mut *tx)
            .await?;
        if result.rows_affected() != 1 {
            return Err(if self.demo {
                Failure::Retry(2)
            } else {
                Failure::Busy
            });
        }
        Ok(tx)
    }

    pub(super) async fn challenge(&self, ValidIdentity(id): ValidIdentity) -> Result<String> {
        let nonce = Uuid::new_v4();
        sqlx::query("INSERT INTO challenges (nonce,address,device,expires_at) VALUES ($1,$2,$3,now()+interval '60 seconds')")
            .bind(nonce).bind(id.address).bind(id.device).execute(&self.pool).await?;
        Ok(nonce.simple().to_string())
    }

    pub(super) async fn login(&self, parsed: ParsedProof) -> Result<Value> {
        let ParsedProof {
            proof: p,
            nonce,
            key,
            sig,
        } = parsed;
        key.verify_strict(
            challenge_text(&p.address, p.device, &p.nonce).as_bytes(),
            &sig,
        )
        .map_err(|_| Failure::Unauthorized)?;
        let consumed=sqlx::query("DELETE FROM challenges WHERE nonce=$1 AND address=$2 AND device=$3 AND expires_at>now()")
            .bind(nonce).bind(&p.address).bind(p.device).execute(&self.pool).await?;
        if consumed.rows_affected() != 1 {
            return Err(Failure::Unauthorized);
        }
        let exp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Failure::Unavailable)?
            .as_secs()
            + 900;
        let c = Claims {
            sub: p.address,
            device: p.device,
            aud: AUD.into(),
            iss: ISS.into(),
            exp,
        };
        let token = encode(
            &Header::new(Algorithm::HS256),
            &c,
            &EncodingKey::from_secret(&self.key),
        )
        .map_err(|_| Failure::Unavailable)?;
        let chat = self.current(&c, false).await?;
        Ok(json!({"token":token,"session":chat.id,"history":chat.history}))
    }

    pub fn claims(&self, headers: &HeaderMap) -> Result<Claims> {
        let mut credentials = headers.get_all(header::AUTHORIZATION).iter();
        let token = credentials
            .next()
            .filter(|_| credentials.next().is_none())
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "))
            .ok_or(Failure::Unauthorized)?;
        let mut v = Validation::new(Algorithm::HS256);
        v.leeway = 0;
        v.set_audience(&[AUD]);
        v.set_issuer(&[ISS]);
        v.set_required_spec_claims(&["sub", "exp", "iss", "aud"]);
        decode::<Claims>(token, &DecodingKey::from_secret(&self.key), &v)
            .map(|d| d.claims)
            .map_err(|_| Failure::Unauthorized)
    }

    pub(crate) async fn check_session(&self, c: &Claims, id: Uuid) -> Result<()> {
        let valid=sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM chats WHERE address=$1 AND device=$2 AND session=$3 AND expires_at>now())")
            .bind(&c.sub).bind(c.device).bind(id).fetch_one(&self.pool).await?;
        if valid {
            Ok(())
        } else {
            Err(Failure::Conflict)
        }
    }

    pub async fn current(&self, c: &Claims, reset: bool) -> Result<Chat> {
        let (id,revision,DbJson(history))=sqlx::query_as::<_,(Uuid,i64,DbJson<History>)>(
           "INSERT INTO chats (address,device,session,expires_at) VALUES ($1,$2,$3,now()+interval '24 hours')
            ON CONFLICT(address,device) DO UPDATE SET
            session=CASE WHEN $4 OR chats.expires_at<=now() THEN excluded.session ELSE chats.session END,
            history=CASE WHEN $4 OR chats.expires_at<=now() THEN '[]'::jsonb ELSE chats.history END,
            expires_at=excluded.expires_at RETURNING session,revision,history")
            .bind(&c.sub).bind(c.device).bind(Uuid::new_v4()).bind(reset).fetch_one(&self.pool).await?;
        Ok(Chat {
            id,
            revision,
            history,
        })
    }

    pub async fn save(&self, c: &Claims, mut chat: Chat, q: String, a: String) -> Result<()> {
        if chat.history.len() >= 24 {
            chat.history.pop_front();
        }
        chat.history.push_back((q, a));
        let res = sqlx::query(
            "UPDATE chats SET history=$1, revision=revision+1,expires_at=now()+interval '24 hours'
            WHERE address=$2 AND device=$3 AND session=$4 AND revision=$5 AND expires_at>now()",
        )
        .bind(DbJson(chat.history))
        .bind(&c.sub)
        .bind(c.device)
        .bind(chat.id)
        .bind(chat.revision)
        .execute(&self.pool)
        .await?;
        if res.rows_affected() != 1 {
            return Err(Failure::Conflict);
        }
        Ok(())
    }
}

#[cfg(test)]
impl Store {
    async fn admit_chat(&self, address: &str) -> Result<()> {
        self.begin_chat(address).await?.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{sync::Barrier, task::JoinSet};

    async fn store() -> Store {
        let url = std::env::var("CWALLET_TEST_DATABASE_URL").expect("Use server/check.sh");
        let pool = PgPool::connect(&url).await.unwrap();
        sqlx::raw_sql(include_str!("../schema.sql"))
            .execute(&pool)
            .await
            .unwrap();
        Store {
            pool,
            key: vec![],
            demo: false,
        }
    }

    fn wallet() -> String {
        let mut seed = [0; 32];
        getrandom::fill(&mut seed).unwrap();
        let key = ed25519_dalek::SigningKey::from_bytes(&seed);
        solana_pubkey::Pubkey::new_from_array(key.verifying_key().to_bytes()).to_string()
    }

    #[tokio::test]
    async fn demo_retains_cooldown_across_logins_and_mode_changes() {
        let mut client = store().await;
        client.demo = true;
        let owner = wallet();
        client.admit_chat(&owner).await.unwrap();
        assert!(matches!(
            client.admit_chat(&owner).await,
            Err(Failure::Retry(2))
        ));
        sqlx::query("UPDATE chat_admissions SET latest_at=now()-interval '2 seconds' WHERE wallet_hash=sha256($1)")
            .bind(owner.as_bytes()).execute(&client.pool).await.unwrap();
        client.admit_chat(&owner).await.unwrap();
        client.demo = false;
        assert!(matches!(
            client.admit_chat(&owner).await,
            Err(Failure::Busy)
        ));
    }

    #[tokio::test]
    async fn demo_serializes_same_signer_across_instances_and_preserves_failed_admissions() {
        let mut a = store().await;
        let mut b = store().await;
        a.demo = true;
        b.demo = true;
        let owner = wallet();
        // A denied in-memory admission drops this transaction before any provider call.
        a.begin_chat(&owner)
            .await
            .unwrap()
            .rollback()
            .await
            .unwrap();
        let (one, two) = tokio::join!(a.admit_chat(&owner), b.admit_chat(&owner));
        assert!(matches!(
            (one, two),
            (Ok(()), Err(Failure::Retry(2))) | (Err(Failure::Retry(2)), Ok(()))
        ));
        b.admit_chat(&wallet()).await.unwrap();
    }

    #[tokio::test]
    async fn demo_accepts_at_two_seconds_exactly_and_rejections_never_extend_the_window() {
        let client = store().await;
        let owner = wallet();
        let sql = ADMIT_DEMO.replace(
            "clock_timestamp()",
            "(timestamptz '2020-01-01 12:00:59+00' + $2::bigint * interval '1 microsecond')",
        );
        for (micros, accepted) in [
            (0_i64, true),
            (0, false),
            (1_999_999, false),
            (2_000_000, true),
            (2_000_001, false),
            (3_999_999, false),
            (4_000_000, true),
        ] {
            let result = sqlx::query(&sql)
                .bind(owner.as_bytes())
                .bind(micros)
                .execute(&client.pool)
                .await
                .unwrap();
            assert_eq!(result.rows_affected() == 1, accepted, "{micros}");
        }
    }

    #[tokio::test]
    async fn chat_burst_is_atomic_and_survives_reconnection() {
        let stores = [Arc::new(store().await), Arc::new(store().await)];
        let owner = wallet();
        let start = Arc::new(Barrier::new(24));
        let mut burst = JoinSet::new();
        for n in 0..24 {
            let client = stores[n % 2].clone();
            let gate = start.clone();
            let address = owner.clone();
            burst.spawn(async move {
                gate.wait().await;
                client.admit_chat(&address).await
            });
        }
        let mut accepted = 0;
        while let Some(task) = burst.join_next().await {
            match task.unwrap() {
                Ok(()) => accepted += 1,
                Err(Failure::Busy) => {}
                other => panic!("unexpected admission result {other:?}"),
            }
        }
        assert_eq!(accepted, 2);
        for client in stores {
            client.pool.close().await;
        }
        let restarted = store().await;
        assert!(matches!(
            restarted.admit_chat(&owner).await,
            Err(Failure::Busy)
        ));
        let other = wallet();
        restarted.admit_chat(&other).await.unwrap();
        restarted.admit_chat(&other).await.unwrap();
        assert!(matches!(
            restarted.admit_chat(&other).await,
            Err(Failure::Busy)
        ));
        restarted.pool.close().await;
        assert!(matches!(
            restarted.admit_chat(&owner).await,
            Err(Failure::Unavailable)
        ));
    }

    #[tokio::test]
    async fn chat_window_expires_each_admission_at_exactly_sixty_seconds() {
        let client = store().await;
        let owner = wallet();
        // Substitute only the clock, so the real SQL can be exercised at microsecond precision.
        let sql = ADMIT_CHAT.replace(
            "clock_timestamp()",
            "(timestamptz '2020-01-01 12:00:30+00' + $2::bigint * interval '1 microsecond')",
        );
        for (micros, accepted) in [
            (0_i64, true),
            (20_000_000, true),
            (30_000_000, false), // crossing the wall-clock minute grants no capacity
            (59_999_999, false),
            (60_000_000, true),
            (60_000_001, false),
            (79_999_999, false),
            (80_000_000, true),
            (140_000_000, true),
            (140_000_000, true),
            (140_000_000, false),
        ] {
            let result = sqlx::query(&sql)
                .bind(owner.as_bytes())
                .bind(micros)
                .execute(&client.pool)
                .await
                .unwrap();
            assert_eq!(result.rows_affected() == 1, accepted, "{micros}");
        }
    }

    #[tokio::test]
    async fn chat_pruning_uses_the_newest_admission_only() {
        let client = store().await;
        let owner = wallet();
        client.admit_chat(&owner).await.unwrap();
        client.admit_chat(&owner).await.unwrap();
        sqlx::query("UPDATE chat_admissions SET previous_at=now()-interval '61 seconds' WHERE wallet_hash=sha256($1)")
            .bind(owner.as_bytes())
            .execute(&client.pool)
            .await
            .unwrap();
        client.prune().await.unwrap();
        client.admit_chat(&owner).await.unwrap();
        assert!(matches!(
            client.admit_chat(&owner).await,
            Err(Failure::Busy)
        ));
        sqlx::query(
            "UPDATE chat_admissions SET previous_at=now()-interval '61 seconds',
                     latest_at=now()-interval '60 seconds' WHERE wallet_hash=sha256($1)",
        )
        .bind(owner.as_bytes())
        .execute(&client.pool)
        .await
        .unwrap();
        client.prune().await.unwrap();
        let removed = sqlx::query("SELECT 1 FROM chat_admissions WHERE wallet_hash=sha256($1)")
            .bind(owner.as_bytes())
            .fetch_optional(&client.pool)
            .await
            .unwrap();
        assert!(removed.is_none());
        client.admit_chat(&owner).await.unwrap();
        client.admit_chat(&owner).await.unwrap();
    }
}
