-- The claim order index computed `due_at + priority * 600000`, which is
-- out of the bigint range for a job due near the end of time (a run time
-- or claim lapse close to i64::MAX ms): such a job could not be written.
-- The due time is capped first, 3 * 600000 ms (the aging of the lowest
-- level) below the largest bigint, so the sum always fits; jobs beyond the
-- cap are never due in practice, and among themselves they sort by ID.

DROP INDEX {s}.jobs_claim_order;
CREATE INDEX jobs_claim_order ON {s}.jobs
    (queue, (least(due_at, 9223372036852975807) + priority * 600000::bigint), id);
