-- The consumable ledger: one row per credited entitlement, written in the
-- same transaction as the credit itself, so a purchase is credited
-- exactly when its row exists. The primary key makes a second credit of
-- the same entitlement impossible, whatever the number of processes.

CREATE TABLE {s}.consumable_ledger (
    entitlement_id bigint PRIMARY KEY,
    application_id bigint NOT NULL,
    -- Store time of the transaction that credited the entitlement.
    credited_at    bigint NOT NULL,
    -- Store time at which consuming it on Discord was confirmed, or NULL
    -- while it still has to be consumed.
    finished_at    bigint,
    -- How it finished: 'consumed', or 'deleted' when Discord deleted the
    -- entitlement (a refund) before it was consumed.
    outcome        text CHECK (outcome IN ('consumed', 'deleted')),
    CHECK ((finished_at IS NULL) = (outcome IS NULL))
);

-- The credited entitlements that still have to be consumed, oldest first.
CREATE INDEX consumable_ledger_unfinished ON {s}.consumable_ledger (credited_at, entitlement_id)
    WHERE finished_at IS NULL;

-- Balances credited by the ledger, per owner (a user or guild ID) and
-- currency. Never negative.
CREATE TABLE {s}.balances (
    owner    bigint NOT NULL,
    currency text   NOT NULL,
    balance  bigint NOT NULL CHECK (balance >= 0),
    PRIMARY KEY (owner, currency)
);
