-- Job queues and their dead sets.
--
-- A job is due when `due_at` has passed: its run time while it waits, the
-- lapse of its claim while it is claimed, so a lapsed claim is found like
-- any due job. Claims take due jobs by `due_at` plus 600000 ms (the aging
-- of one priority level, `JobPriority::AGING`) per level, then by ID.

-- Job IDs (kept by dead jobs) and claim tokens.
CREATE SEQUENCE {s}.job_ids;
CREATE SEQUENCE {s}.claims;

CREATE TABLE {s}.jobs (
    id           bigint   PRIMARY KEY,
    queue        text     NOT NULL,
    -- 0 high, 1 normal, 2 low, 3 bulk.
    priority     smallint NOT NULL CHECK (priority BETWEEN 0 AND 3),
    payload      bytea    NOT NULL,
    checkpoint   bytea,
    unique_key   text,
    attempt      integer  NOT NULL DEFAULT 0,
    run_at       bigint   NOT NULL,
    due_at       bigint   NOT NULL,
    -- The claim token, worker and lapse while claimed, else NULL.
    claim        bigint,
    worker       text,
    locked_until bigint,
    -- The newest failed attempts, oldest first:
    -- [{"attempt": int, "at": ms, "message": text}].
    errors       jsonb    NOT NULL DEFAULT '[]'
);

-- A unique key is held by one job of a queue at a time; dead jobs keep
-- theirs in their own table and do not hold it.
CREATE UNIQUE INDEX jobs_unique_key ON {s}.jobs (queue, unique_key)
    WHERE unique_key IS NOT NULL;
CREATE INDEX jobs_claim_order ON {s}.jobs (queue, (due_at + priority * 600000::bigint), id);
CREATE INDEX jobs_due_at ON {s}.jobs (queue, due_at);
CREATE INDEX jobs_queue_id ON {s}.jobs (queue, id);

CREATE TABLE {s}.dead_jobs (
    id         bigint   PRIMARY KEY,
    queue      text     NOT NULL,
    priority   smallint NOT NULL CHECK (priority BETWEEN 0 AND 3),
    payload    bytea    NOT NULL,
    checkpoint bytea,
    unique_key text,
    attempt    integer  NOT NULL,
    errors     jsonb    NOT NULL,
    reason     text     NOT NULL,
    died_at    bigint   NOT NULL
);

CREATE INDEX dead_jobs_queue_id ON {s}.dead_jobs (queue, id);
CREATE INDEX dead_jobs_died_at ON {s}.dead_jobs (queue, died_at);

-- `errors` with a failed attempt appended, keeping the newest ten.
CREATE FUNCTION {s}.push_error(errors jsonb, attempt integer, at bigint, message text)
RETURNS jsonb
LANGUAGE sql IMMUTABLE
AS $$
    SELECT coalesce(jsonb_agg(e ORDER BY n), '[]'::jsonb)
    FROM (
        SELECT e, n
        FROM jsonb_array_elements(
            errors || jsonb_build_array(
                jsonb_build_object('attempt', attempt, 'at', at, 'message', message)))
            WITH ORDINALITY AS x(e, n)
        ORDER BY n DESC
        LIMIT 10
    ) AS newest
$$;

-- Adds a job to a queue, or finds the job that holds its unique key.
-- Callable in the caller's own transaction: the job becomes visible when
-- that transaction commits, and is never added if it rolls back.
-- `job_run_at` NULL means now; `store_now` overrides the server's clock
-- (tests).
CREATE FUNCTION {s}.enqueue(
    queue_name text,
    job_payload bytea,
    job_run_at bigint,
    job_unique_key text,
    job_priority smallint,
    store_now bigint DEFAULT NULL
)
RETURNS TABLE (created boolean, id bigint)
LANGUAGE plpgsql
AS $$
DECLARE
    run bigint := coalesce(job_run_at, store_now, {s}.now_ms());
    found_id bigint;
BEGIN
    LOOP
        INSERT INTO {s}.jobs AS j (id, queue, priority, payload, unique_key, run_at, due_at)
        VALUES (nextval('{s}.job_ids'), queue_name, job_priority, job_payload, job_unique_key,
                run, run)
        ON CONFLICT (queue, unique_key) WHERE unique_key IS NOT NULL DO NOTHING
        RETURNING j.id INTO found_id;
        IF found_id IS NOT NULL THEN
            created := true;
            id := found_id;
            RETURN NEXT;
            RETURN;
        END IF;
        SELECT j.id INTO found_id FROM {s}.jobs AS j
        WHERE j.queue = queue_name AND j.unique_key = job_unique_key;
        IF found_id IS NOT NULL THEN
            created := false;
            id := found_id;
            RETURN NEXT;
            RETURN;
        END IF;
        -- The holder finished in between: try again.
    END LOOP;
END
$$;

-- Moves a dead job back to its queue, waiting until `retry_at` with no
-- attempts used. No row when the dead set has no such job; the holder of
-- its unique key (created false) when another job holds it.
CREATE FUNCTION {s}.retry_dead(queue_name text, dead_id bigint, retry_at bigint)
RETURNS TABLE (created boolean, id bigint)
LANGUAGE plpgsql
AS $$
DECLARE
    dead {s}.dead_jobs%ROWTYPE;
    found_id bigint;
BEGIN
    SELECT * INTO dead FROM {s}.dead_jobs AS d
    WHERE d.queue = queue_name AND d.id = dead_id
    FOR UPDATE;
    IF NOT FOUND THEN
        RETURN;
    END IF;
    LOOP
        INSERT INTO {s}.jobs AS j
            (id, queue, priority, payload, checkpoint, unique_key, attempt, run_at, due_at, errors)
        VALUES (dead.id, dead.queue, dead.priority, dead.payload, dead.checkpoint,
                dead.unique_key, 0, retry_at, retry_at, dead.errors)
        ON CONFLICT (queue, unique_key) WHERE unique_key IS NOT NULL DO NOTHING
        RETURNING j.id INTO found_id;
        IF found_id IS NOT NULL THEN
            DELETE FROM {s}.dead_jobs AS d WHERE d.id = dead_id;
            created := true;
            id := found_id;
            RETURN NEXT;
            RETURN;
        END IF;
        SELECT j.id INTO found_id FROM {s}.jobs AS j
        WHERE j.queue = dead.queue AND j.unique_key = dead.unique_key;
        IF found_id IS NOT NULL THEN
            created := false;
            id := found_id;
            RETURN NEXT;
            RETURN;
        END IF;
    END LOOP;
END
$$;
