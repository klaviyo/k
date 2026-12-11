-- Add monotonic event cursor watermarks for cursor-based watch sources
-- (e.g. Slack thread message `ts`, Linear RFC3339 timestamps).

alter table watch.session_watches
    add column if not exists cursor text,
    add column if not exists pending_cursor text;

alter table watch.watch_dispatches
    add column if not exists since_cursor text;

alter table watch.watch_dispatches
    add column if not exists target_cursor text;

-- Slack accepts variable-width Unix seconds. Keep the API value intact and
-- compare a fixed-width key, including six fractional digits.
create function watch.cursor_order_key(resource_key text, cursor_value text)
returns text language sql immutable strict parallel safe
return case when resource_key like 'slack:thread:%'
    then lpad(cursor_value, 19, '0')
    else cursor_value
end;

-- Legacy keys may have lowercased Slack IDs and unpadded timestamps. When
-- several active keys normalize to the same value, keep the canonical row
-- if one exists, otherwise migrate just one of the legacy rows.
with candidates as (
    select id, principal, role, status, resource_key,
        'slack:thread:' || upper(split_part(resource_key, ':', 3))
        || ':' || split_part(split_part(resource_key, ':', 4), '.', 1)::bigint::text
        || '.' || rpad(split_part(resource_key, '.', 2), 6, '0') as canonical_key
    from watch.session_watches
    where resource_key ~ '^slack:thread:[cgdCGD][a-zA-Z0-9]+:[0-9]{1,12}[.][0-9]{1,6}$'
), ranked as (
    select *, row_number() over (
        partition by principal, canonical_key, role, (status in ('active', 'paused'))
        order by (resource_key = canonical_key) desc, id
    ) as position
    from candidates
)
update watch.session_watches w
set resource_key = r.canonical_key
from ranked r
where w.id = r.id
  and r.resource_key <> r.canonical_key
  and (r.status not in ('active', 'paused') or r.position = 1);
