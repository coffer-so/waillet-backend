CREATE TABLE IF NOT EXISTS challenges (
    nonce uuid PRIMARY KEY,
    address text NOT NULL,
    device uuid NOT NULL,
    expires_at timestamptz NOT NULL
);
CREATE INDEX IF NOT EXISTS challenges_expiry ON challenges (expires_at);
CREATE TABLE IF NOT EXISTS chats (
    address text NOT NULL,
    device uuid NOT NULL,
    session uuid NOT NULL,
    revision bigint NOT NULL DEFAULT 0,
    history jsonb NOT NULL DEFAULT '[]' CONSTRAINT chats_history_24 CHECK (jsonb_array_length(history) <= 24),
    expires_at timestamptz NOT NULL,
    PRIMARY KEY (address, device)
);
CREATE INDEX IF NOT EXISTS chats_expiry ON chats (expires_at);

-- Preserve every existing session when widening the original six-pair check.
DO $$
BEGIN
    PERFORM pg_advisory_xact_lock(hashtext('waillet.chats.history.24'));
    IF EXISTS (SELECT FROM pg_constraint WHERE conrelid = 'chats'::regclass
               AND conname = 'chats_history_check') THEN
        ALTER TABLE chats DROP CONSTRAINT chats_history_check,
            ADD CONSTRAINT chats_history_24 CHECK (jsonb_array_length(history) <= 24);
    END IF;
END $$;

-- Only the latest two admissions matter to a rolling two-per-minute limit.
CREATE TABLE IF NOT EXISTS chat_admissions (
    wallet_hash bytea PRIMARY KEY CHECK (octet_length(wallet_hash) = 32),
    previous_at timestamptz,
    latest_at timestamptz NOT NULL,
    CHECK (previous_at <= latest_at)
);
CREATE INDEX IF NOT EXISTS chat_admissions_expiry ON chat_admissions (latest_at);

-- One aggregate per UTC admission day. No wallet IDs or prompts are stored.
CREATE TABLE IF NOT EXISTS model_usage (
    day date PRIMARY KEY,
    input_tokens bigint NOT NULL DEFAULT 0 CHECK (input_tokens >= 0),
    output_tokens bigint NOT NULL DEFAULT 0 CHECK (output_tokens >= 0),
    calls bigint NOT NULL CHECK (calls >= 0),
    unknown_calls bigint NOT NULL CHECK (unknown_calls BETWEEN 0 AND calls),
    reserved_tokens bigint NOT NULL CHECK (reserved_tokens >= 0)
);

-- Rolling 5 second / minute / hour quotas count every accepted FAQ call.
CREATE TABLE IF NOT EXISTS faq_events (
    ip_hash bytea NOT NULL CHECK (octet_length(ip_hash) = 32),
    admitted_at timestamptz NOT NULL,
    PRIMARY KEY (ip_hash, admitted_at)
);
CREATE INDEX IF NOT EXISTS faq_expiry ON faq_events (admitted_at);

-- Preserve the prior release's live 60-second entries across upgrades.
DO $$
BEGIN
    IF to_regclass('faq_admissions') IS NOT NULL THEN
        WITH migrated AS (DELETE FROM faq_admissions RETURNING ip_hash, admitted_at)
        INSERT INTO faq_events (ip_hash, admitted_at)
            SELECT ip_hash, admitted_at FROM migrated WHERE admitted_at > now() - interval '60 seconds'
            ON CONFLICT DO NOTHING;
    END IF;
END $$;

-- No HTTP, chat or Telegram enrollment. An operator grants expiring access
-- to the SHA-256 digest of the canonical, signed Solana login address.
CREATE TABLE IF NOT EXISTS inference_clients (
    wallet_hash bytea PRIMARY KEY CHECK (octet_length(wallet_hash) = 32),
    expires_at timestamptz NOT NULL
);
-- Charges include outstanding calls. Unknown usage stays charged until UTC rollover.
ALTER TABLE model_usage ADD COLUMN IF NOT EXISTS faq_charged bigint NOT NULL DEFAULT 0 CHECK (faq_charged >= 0);
ALTER TABLE model_usage ADD COLUMN IF NOT EXISTS guest_charged bigint NOT NULL DEFAULT 0 CHECK (guest_charged >= 0);
