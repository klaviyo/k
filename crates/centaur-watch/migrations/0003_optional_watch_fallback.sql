-- Make periodic fallback reconciliation opt-in per watch (`fallback_seconds` NULL/0 = disabled).
-- Existing watches created under the old implicit 15-minute default are migrated to event-only
-- (`fallback_at = NULL`) since they never explicitly opted in.

alter table watch.session_watches
    alter column fallback_at drop not null,
    add column if not exists fallback_seconds integer
        check (fallback_seconds is null or (fallback_seconds >= 60 and fallback_seconds <= 86400));

update watch.session_watches
set fallback_at = null
where fallback_seconds is null
  and fallback_at is not null;
