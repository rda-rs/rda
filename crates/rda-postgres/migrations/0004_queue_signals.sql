-- Wake-up signals for workers: a NOTIFY on the channel `rda_queues` when a
-- job is added to a queue (`enqueue`, `retry_dead`, or an insert in the
-- caller's own transaction) and when a released job becomes due earlier
-- than its claim would have lapsed (a retry, a release at shutdown).
--
-- The payload is `<schema>:<queue>`, or `<schema>` alone for a queue name
-- too long for a notification, which wakes the workers of every queue of
-- the schema. A notification is sent when the transaction commits, so a
-- job added in a transaction that rolls back wakes nobody.

CREATE FUNCTION {s}.wake_workers()
RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    PERFORM pg_notify(
        'rda_queues',
        CASE WHEN octet_length(NEW.queue) <= 7000 THEN '{n}:' || NEW.queue ELSE '{n}' END);
    RETURN NULL;
END
$$;

CREATE TRIGGER jobs_wake_on_insert
    AFTER INSERT ON {s}.jobs
    FOR EACH ROW EXECUTE FUNCTION {s}.wake_workers();

CREATE TRIGGER jobs_wake_on_release
    AFTER UPDATE OF due_at ON {s}.jobs
    FOR EACH ROW
    WHEN (NEW.claim IS NULL AND NEW.due_at < OLD.due_at)
    EXECUTE FUNCTION {s}.wake_workers();
