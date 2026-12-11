/**
 * Shared TypeScript wire contract and HTTP relay helper for `centaur-watch`,
 * kept in 1:1 lockstep with `crates/centaur-watch` via
 * `packages/watch-events/signal-kinds.json` drift tests.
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

export const SLACK_WATCH_SIGNAL_KINDS = ["slack.message"] as const;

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
  fallback_seconds: number | null;
  fallback_at: string | null;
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

export type WatchSignalRelayFetch = (
  input: RequestInfo | URL,
  init?: RequestInit,
) => Promise<Response>;

export class WatchSignalRelayError extends Error {
  readonly status: number;

  constructor(message: string, status = 502) {
    super(message);
    this.name = "WatchSignalRelayError";
    this.status = status;
  }
}

export type PostWatchSignalsOptions = {
  apiUrl: string;
  apiKey?: string;
  fetch?: WatchSignalRelayFetch;
  /** Per-attempt HTTP timeout in milliseconds. Default: 2000. */
  timeoutMs?: number;
  /** Number of retries on transient errors (network/timeout/429/5xx). Default: 0. */
  retries?: number;
  /** Delay between retries in milliseconds. Default: 250. */
  retryDelayMs?: number;
  /**
   * When true (default), non-429 4xx responses from `api-rs` are treated as
   * permanent client errors (reported via `onClientError` and skipped without
   * retrying or throwing). Set false to throw `WatchSignalRelayError` on any
   * non-2xx response.
   */
  ignoreClientErrors?: boolean;
  onClientError?: (info: {
    status: number;
    signal: InboundWatchSignal;
  }) => void;
};

const DEFAULT_RELAY_TIMEOUT_MS = 2_000;
const DEFAULT_RETRY_DELAY_MS = 250;

function isRetryableStatus(status: number): boolean {
  return status === 429 || status >= 500;
}

function isPermanentClientError(status: number): boolean {
  return status >= 400 && status < 500 && status !== 429;
}

async function sleep(ms: number): Promise<void> {
  if (ms <= 0) return;
  await new Promise((resolve) => setTimeout(resolve, ms));
}

/**
 * Shared HTTP relay helper that posts pointer-only watch signals to
 * `POST /api/internal/watch/signals`. Returns the number of signals accepted
 * with a 2xx response.
 */
export async function postWatchSignals(
  signals: readonly InboundWatchSignal[],
  options: PostWatchSignalsOptions,
): Promise<number> {
  if (signals.length === 0) return 0;

  const fetchFn = options.fetch ?? fetch;
  const baseUrl = options.apiUrl.endsWith("/")
    ? options.apiUrl
    : `${options.apiUrl}/`;
  const url = new URL("api/internal/watch/signals", baseUrl).toString();
  const headers: Record<string, string> = {
    "content-type": "application/json",
  };
  if (options.apiKey) {
    headers.authorization = `Bearer ${options.apiKey}`;
  }

  const timeoutMs = options.timeoutMs ?? DEFAULT_RELAY_TIMEOUT_MS;
  const maxRetries = Math.max(0, options.retries ?? 0);
  const retryDelayMs = Math.max(0, options.retryDelayMs ?? DEFAULT_RETRY_DELAY_MS);
  const ignoreClientErrors = options.ignoreClientErrors ?? true;

  let delivered = 0;

  for (const signal of signals) {
    const body = JSON.stringify(signal);
    for (let attempt = 0; attempt <= maxRetries; attempt++) {
      let response: Response;
      try {
        response = await fetchFn(url, {
          method: "POST",
          headers,
          body,
          signal: AbortSignal.timeout(timeoutMs),
        });
      } catch (error) {
        if (attempt < maxRetries) {
          await sleep(retryDelayMs);
          continue;
        }
        throw new WatchSignalRelayError(
          `watch signal relay network error: ${error instanceof Error ? error.message : String(error)}`,
          502,
        );
      }

      if (response.ok) {
        delivered += 1;
        break;
      }

      if (ignoreClientErrors && isPermanentClientError(response.status)) {
        options.onClientError?.({ status: response.status, signal });
        break;
      }

      if (isRetryableStatus(response.status) && attempt < maxRetries) {
        await sleep(retryDelayMs);
        continue;
      }

      throw new WatchSignalRelayError(
        `watch signal relay returned HTTP ${response.status}`,
        response.status === 503 ? 503 : 502,
      );
    }
  }

  return delivered;
}
