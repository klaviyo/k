import {
  postWatchSignals,
  WatchSignalRelayError,
  type InboundWatchSignal,
  type SlackWatchSignalKind
} from '@centaur/watch-events'
import { sessionThreadKey } from './session-api'
import type { SlackbotV2Options } from './types'
import { isJsonObject, stringValue } from './utils'

export { WatchSignalRelayError }
export type { SlackWatchSignalKind }
export type WatchSignalPayload = InboundWatchSignal<SlackWatchSignalKind>

type WatchMappingOptions = Pick<SlackbotV2Options, 'botSlug' | 'botUserId' | 'ignoredWatchBotUserIds'>

export type WatchEventDeduper = {
  /** Claim a Slack event ID, returning a release callback on success or null if already claimed. */
  claim: (eventId: string) => (() => void) | null
}

export type WatchRelayConfig = WatchMappingOptions & Pick<
  SlackbotV2Options, 'apiUrl' | 'apiKey' | 'fetch' | 'logger' | 'watchEventDeduper'
> & {
  timeoutMs?: number
  retryDelayMs?: number
}

const REPLY_SUBTYPES = new Set(['thread_broadcast', 'file_share', 'bot_message', 'me_message'])

/** Claim each Slack event once across the bot instances in this process. */
export function createWatchEventDeduper(maxEntries = 2_000, ttlMs = 60_000): WatchEventDeduper {
  const entriesById = new Map<string, { expiresAt: number }>()
  return {
    claim(eventId) {
      const now = Date.now()
      const existing = entriesById.get(eventId)
      if (existing !== undefined && existing.expiresAt > now) return null
      const entry = { expiresAt: now + ttlMs }
      entriesById.delete(eventId)
      entriesById.set(eventId, entry)
      if (entriesById.size > maxEntries) {
        const oldest = entriesById.keys().next()
        if (!oldest.done) entriesById.delete(oldest.value)
      }
      return () => {
        if (entriesById.get(eventId) === entry) entriesById.delete(eventId)
      }
    }
  }
}

function isSlackChannel(value: unknown): value is string {
  return typeof value === 'string' && /^[CGD][A-Z0-9]+$/i.test(value)
}

function isSlackTimestamp(value: unknown): value is string {
  return typeof value === 'string' && /^\d+\.\d+$/.test(value)
}

/** Map accepted Slack thread reply events to pointers without forwarding webhook content. */
export function mapSlackWebhookToWatchSignals(
  rawPayload: unknown,
  options: WatchMappingOptions = {}
): WatchSignalPayload[] {
  if (!isJsonObject(rawPayload) || rawPayload.type !== 'event_callback') return []
  const event = rawPayload.event
  if (!isJsonObject(event) || event.type !== 'message') return []

  const botProfile = isJsonObject(event.bot_profile) ? event.bot_profile : undefined
  const ignoredBotUserIds = options.ignoredWatchBotUserIds?.()
  if ([event.user, botProfile?.user_id].some(userId =>
    typeof userId === 'string' && (userId === options.botUserId || ignoredBotUserIds?.has(userId))
  )) return []

  const { channel, subtype, thread_ts: threadTs, ts } = event
  if (subtype !== undefined && (typeof subtype !== 'string' || !REPLY_SUBTYPES.has(subtype))) return []
  if (!isSlackChannel(channel) || !isSlackTimestamp(threadTs) || !isSlackTimestamp(ts) || ts === threadTs) return []

  return [{
    kind: 'slack.message',
    resource_key: `slack:thread:${channel.toUpperCase()}:${threadTs}`,
    origin_thread_key: sessionThreadKey(options, `slack:${channel}:${threadTs}`),
    cursor: ts,
    debounce_seconds: 5
  }]
}

export async function relaySlackWatchSignals(rawBody: string, config: WatchRelayConfig): Promise<number> {
  let payload: unknown
  try {
    payload = JSON.parse(rawBody)
  } catch {
    return 0
  }
  if (!isJsonObject(payload)) return 0

  const signals = mapSlackWebhookToWatchSignals(payload, config)
  if (signals.length === 0) return 0
  const eventId = stringValue(payload.event_id)
  let releaseClaim: (() => void) | null = null
  if (eventId && config.watchEventDeduper) {
    releaseClaim = config.watchEventDeduper.claim(eventId)
    if (!releaseClaim) return 0
  }

  try {
    return await postWatchSignals(signals, {
      apiUrl: config.apiUrl,
      apiKey: config.apiKey,
      fetch: config.fetch,
      timeoutMs: config.timeoutMs,
      retries: 1,
      retryDelayMs: config.retryDelayMs,
      ignoreClientErrors: true,
      onClientError: ({ status }) => {
        config.logger?.warn('slackbotv2_watch_signal_relay_rejected', { status, slack_event_id: eventId })
      }
    })
  } catch (error) {
    releaseClaim?.()
    throw error
  }
}
