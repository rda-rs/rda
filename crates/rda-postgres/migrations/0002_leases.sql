-- Leases. A row stays after its lease is released or expires, so the
-- fence of a key never goes back.

CREATE TABLE {s}.leases (
    key        text   PRIMARY KEY,
    -- The holder, or NULL after a release.
    owner      text,
    -- Incremented whenever the key gets a new owner.
    fence      bigint NOT NULL,
    -- Store time at which the lease ends unless renewed.
    expires_at bigint NOT NULL
);
