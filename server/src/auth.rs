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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub address: String,
    pub device: Uuid,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proof {
    pub address: String,
    pub device: Uuid,
    pub nonce: String,
    pub signature: String,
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

impl Store {
    pub async fn prune(&self) -> Result<()> {
        sqlx::query("DELETE FROM challenges WHERE expires_at <= now()")
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM chats WHERE expires_at <= now()")
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn challenge(&self, id: Identity) -> Result<String> {
        address(&id.address)?;
        if id.device.get_version_num() != 4 || id.device.get_variant() != uuid::Variant::RFC4122 {
            return Err(Failure::Invalid);
        }
        let nonce = Uuid::new_v4();
        sqlx::query("INSERT INTO challenges (nonce,address,device,expires_at) VALUES ($1,$2,$3,now()+interval '60 seconds')")
            .bind(nonce).bind(id.address).bind(id.device).execute(&self.pool).await?;
        Ok(nonce.simple().to_string())
    }

    pub async fn login(&self, p: Proof) -> Result<Value> {
        let pk = address(&p.address)?;
        let nonce = Uuid::parse_str(&p.nonce).map_err(|_| Failure::Unauthorized)?;
        if p.nonce != nonce.simple().to_string() {
            return Err(Failure::Unauthorized);
        }
        let key = VerifyingKey::from_bytes(&pk.to_bytes()).map_err(|_| Failure::Unauthorized)?;
        let sig = STANDARD
            .decode(p.signature)
            .ok()
            .and_then(|b| Signature::from_slice(&b).ok())
            .ok_or(Failure::Unauthorized)?;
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
        let token = headers
            .get(header::AUTHORIZATION)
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
        if chat.history.len() >= 6 {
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
