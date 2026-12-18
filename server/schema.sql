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
    history jsonb NOT NULL DEFAULT '[]' CHECK (jsonb_array_length(history) <= 6),
    expires_at timestamptz NOT NULL,
    PRIMARY KEY (address, device)
);
CREATE INDEX IF NOT EXISTS chats_expiry ON chats (expires_at);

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

-- The public FAQ has its own rolling window. Admission keeps at most 50 rows.
CREATE TABLE IF NOT EXISTS faq_admissions (
    ip_hash bytea PRIMARY KEY CHECK (octet_length(ip_hash) = 32),
    admitted_at timestamptz NOT NULL
);
