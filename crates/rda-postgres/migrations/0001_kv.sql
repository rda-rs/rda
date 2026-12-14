-- Store time and key-value entries.
--
-- `{s}` is the store's schema. Times are Unix milliseconds in `bigint`
-- columns, so they compare without time zone conversions.

-- The store time: the server's clock at the start of the transaction.
CREATE FUNCTION {s}.now_ms() RETURNS bigint
LANGUAGE sql STABLE
AS $$ SELECT floor(extract(epoch FROM now()) * 1000)::bigint $$;

-- Versions of key-value entries; never reused, also after a delete.
CREATE SEQUENCE {s}.kv_version;

CREATE TABLE {s}.kv (
    key        text   PRIMARY KEY,
    value      bytea  NOT NULL,
    version    bigint NOT NULL,
    -- Store time after which the entry reads as absent, or NULL.
    expires_at bigint
);

CREATE INDEX kv_expires_at ON {s}.kv (expires_at) WHERE expires_at IS NOT NULL;
