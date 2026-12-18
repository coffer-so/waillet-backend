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
