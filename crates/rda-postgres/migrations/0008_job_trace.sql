-- The trace context of the work that enqueued a job, as a W3C
-- `traceparent`, so its runs can link back to that trace. NULL for jobs
-- enqueued without one, and for every job saved before this migration.
-- Dead jobs keep it, and a retried dead job takes it back.

ALTER TABLE {s}.jobs ADD COLUMN trace text;
ALTER TABLE {s}.dead_jobs ADD COLUMN trace text;

-- `enqueue` takes the trace context as a last, optional argument, so
-- statements written for the earlier signature keep working.
DROP FUNCTION {s}.enqueue(text, bytea, bigint, text, smallint, bigint);

CREATE FUNCTION {s}.enqueue(
    queue_name text,
    job_payload bytea,
    job_run_at bigint,
    job_unique_key text,
    job_priority smallint,
    store_now bigint DEFAULT NULL,
    job_trace text DEFAULT NULL
)
RETURNS TABLE (created boolean, id bigint)
LANGUAGE plpgsql
AS $$
DECLARE
    run bigint := coalesce(job_run_at, store_now, {s}.now_ms());
    found_id bigint;
BEGIN
    LOOP
        INSERT INTO {s}.jobs AS j (id, queue, priority, payload, unique_key, run_at, due_at, trace)
        VALUES (nextval('{s}.job_ids'), queue_name, job_priority, job_payload, job_unique_key,
                run, run, job_trace)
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

CREATE OR REPLACE FUNCTION {s}.retry_dead(queue_name text, dead_id bigint, retry_at bigint)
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
            (id, queue, priority, payload, checkpoint, unique_key, attempt, run_at, due_at, errors,
             trace)
        VALUES (dead.id, dead.queue, dead.priority, dead.payload, dead.checkpoint,
                dead.unique_key, 0, retry_at, retry_at, dead.errors, dead.trace)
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
