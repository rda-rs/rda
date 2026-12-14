-- The identify queue: shards of one bot in several processes take turns
-- to IDENTIFY, at most once per bucket and interval, in the order they
-- asked. A waiter holds a ticket; the lowest ticket of a bucket is next.
-- A waiter that has not asked again within the stale time gave up and
-- loses its place.

CREATE TABLE {s}.identify_buckets (
    bucket  integer PRIMARY KEY,
    -- Store time from which the next IDENTIFY of the bucket may start.
    open_at bigint  NOT NULL DEFAULT 0,
    -- The last ticket handed out.
    tickets bigint  NOT NULL DEFAULT 0
);

CREATE TABLE {s}.identify_waiters (
    bucket  integer NOT NULL,
    ticket  bigint  NOT NULL,
    -- Store time at which the waiter last asked.
    seen_at bigint  NOT NULL,
    PRIMARY KEY (bucket, ticket)
);

-- One turn of a waiter: `waiter` is its ticket, or NULL for a new one.
-- Returns its ticket and how long it has to wait in ms; 0 grants the
-- permit (and starts the next interval). A waiter behind others is told
-- to ask again after `poll_ms`.
CREATE FUNCTION {s}.identify(
    bucket_id integer,
    waiter bigint,
    interval_ms bigint,
    stale_ms bigint,
    poll_ms bigint,
    store_now bigint DEFAULT NULL
)
RETURNS TABLE (ticket bigint, wait_ms bigint)
LANGUAGE plpgsql
AS $$
DECLARE
    t bigint := coalesce(store_now, {s}.now_ms());
    opens_at bigint;
    mine bigint := waiter;
    head_ticket bigint;
    head_seen bigint;
BEGIN
    INSERT INTO {s}.identify_buckets AS b (bucket) VALUES (bucket_id)
    ON CONFLICT (bucket) DO NOTHING;
    -- Serializes the turns of one bucket.
    SELECT b.open_at INTO opens_at FROM {s}.identify_buckets AS b
    WHERE b.bucket = bucket_id FOR UPDATE;
    IF mine IS NULL THEN
        UPDATE {s}.identify_buckets AS b SET tickets = b.tickets + 1
        WHERE b.bucket = bucket_id RETURNING b.tickets INTO mine;
    END IF;
    -- Also puts back a waiter that was dropped as stale, at its old place.
    INSERT INTO {s}.identify_waiters AS w (bucket, ticket, seen_at)
    VALUES (bucket_id, mine, t)
    ON CONFLICT ON CONSTRAINT identify_waiters_pkey DO UPDATE SET seen_at = t;
    LOOP
        SELECT w.ticket, w.seen_at INTO head_ticket, head_seen
        FROM {s}.identify_waiters AS w
        WHERE w.bucket = bucket_id
        ORDER BY w.ticket
        LIMIT 1;
        EXIT WHEN head_ticket = mine;
        IF head_seen + stale_ms >= t THEN
            ticket := mine;
            wait_ms := poll_ms;
            RETURN NEXT;
            RETURN;
        END IF;
        DELETE FROM {s}.identify_waiters AS w
        WHERE w.bucket = bucket_id AND w.ticket = head_ticket;
    END LOOP;
    ticket := mine;
    IF t < opens_at THEN
        wait_ms := opens_at - t;
        RETURN NEXT;
        RETURN;
    END IF;
    UPDATE {s}.identify_buckets AS b SET open_at = t + interval_ms WHERE b.bucket = bucket_id;
    DELETE FROM {s}.identify_waiters AS w WHERE w.bucket = bucket_id AND w.ticket = mine;
    wait_ms := 0;
    RETURN NEXT;
END
$$;
