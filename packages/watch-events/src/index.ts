/**
 * Shared TypeScript wire contract for `centaur-watch`, kept in 1:1 lockstep with
 * `crates/centaur-watch` via `packages/watch-events/signal-kinds.json` drift tests.
 */

export const GITHUB_WATCH_SIGNAL_KINDS = [
  "github.pr_sync",
  "github.ci_failed",
  "github.ci_passed",
  "github.review_submitted",
  "github.comment",
  "github.pr_closed",
] as const;

export const LINEAR_WATCH_SIGNAL_KINDS = [
  "linear.comment",
  "linear.status_changed",
  "linear.assignee_changed",
  "linear.issue_updated",
  "linear.issue_closed",
] as const;

export const SLACK_WATCH_SIGNAL_KINDS = [
  "slack.message",
  "slack.reaction_added",
] as const;

export const WATCH_SYSTEM_SIGNAL_KINDS = ["watch.fallback"] as const;

export const ALL_WATCH_SIGNAL_KINDS = [
  ...GITHUB_WATCH_SIGNAL_KINDS,
  ...LINEAR_WATCH_SIGNAL_KINDS,
  ...SLACK_WATCH_SIGNAL_KINDS,
  ...WATCH_SYSTEM_SIGNAL_KINDS,
] as const;

export type GithubWatchSignalKind = (typeof GITHUB_WATCH_SIGNAL_KINDS)[number];
export type LinearWatchSignalKind = (typeof LINEAR_WATCH_SIGNAL_KINDS)[number];
export type SlackWatchSignalKind = (typeof SLACK_WATCH_SIGNAL_KINDS)[number];
export type WatchSystemSignalKind = (typeof WATCH_SYSTEM_SIGNAL_KINDS)[number];
export type WatchSignalKind =
  | GithubWatchSignalKind
  | LinearWatchSignalKind
  | SlackWatchSignalKind
  | WatchSystemSignalKind;

export type WatchStatus = "active" | "paused" | "released" | "expired";
export type WatchDispatchPhase =
  | "prepared"
  | "submitted"
  | "completed"
  | "failed"
  | "delivered";

/** Pointer-only payload accepted by `POST /api/internal/watch/signals`. */
export type InboundWatchSignal<
  K extends WatchSignalKind = WatchSignalKind,
> = {
  kind: K;
  /** Additional changes from the same event, applied atomically. */
  kinds?: K[];
  /** Session thread that already received this event directly. */
  origin_thread_key?: string;
  resource_key?: string;
  repo?: string;
  head_sha?: string;
  /**
   * Monotonic event cursor/watermark (e.g. Slack message `ts` or Linear RFC3339
   * timestamp). The completed and in-flight watermarks suppress replayed signals.
   * A successful dispatch advances the completed watermark.
   */
  cursor?: string;
  /** Override whether the signal wakes the session (defaults to true if any kind wakes by default). */
  wake?: boolean;
  /** Expire the watch after a successful wake when true or when any kind is terminal. */
  terminal?: boolean;
  /** Override coalescing debounce window in seconds (`0..=300`). */
  debounce_seconds?: number;
};

/** Durable session subscription row returned by `/api/session/{thread_key}/watches`. */
export interface SessionWatch {
  id: string;
  principal: string;
  resource_key: string;
  role: string;
  thread_key: string;
  requester_id: string | null;
  status: WatchStatus;
  head_sha: string | null;
  cursor: string | null;
  pending_cursor: string | null;
  pending_kinds: WatchSignalKind[];
  expire_on_dispatch: boolean;
  not_before: string | null;
  fallback_at: string;
  expires_at: string;
  created_at: string;
  updated_at: string;
}

/** Outbox handoff row polled from `watch.watch_dispatches` by channel bots. */
export type WatchDispatchRow = {
  id: string;
  thread_key: string;
  execution_id: string;
  resource_key: string;
  role: string;
  kinds: WatchSignalKind[];
};
