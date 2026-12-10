-- Add monotonic event cursor watermarks for cursor-based watch sources
-- (e.g. Slack thread message `ts`, Linear RFC3339 timestamps).

alter table watch.session_watches
    add column if not exists cursor text,
    add column if not exists pending_cursor text;

alter table watch.watch_dispatches
    add column if not exists since_cursor text;
