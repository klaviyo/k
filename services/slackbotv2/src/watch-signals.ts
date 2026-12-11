import type { InboundWatchSignal, SlackWatchSignalKind } from '@centaur/watch-events'
import { sessionThreadKey } from './session-api'
import { isUnverifiedSlackConnectReaction } from './slack-events'
import type { SlackbotV2Options } from './types'
import { errorMessage, isJsonObject, stringValue } from './utils'

export type { SlackWatchSignalKind }
export type WatchSignalPayload = InboundWatchSignal<SlackWatchSignalKind> & {
  origin_thread_key?: string
}

type WatchMappingOptions = Pick<SlackbotV2Options, 'botSlug' | 'botUserId' | 'ignoredWatchBotUserIds'>

export type WatchEventDeduper = (eventId: string) => boolean

export type WatchRelayConfig = WatchMappingOptions & Pick<
  SlackbotV2Options, 'apiUrl' | 'apiKey' | 'fetch' | 'logger' | 'watchEventDeduper'
> & {
  timeoutMs?: number
}

export class WatchSignalRelayError extends Error {
  constructor(message: string, readonly status?: number) {
    super(message)
    this.name = 'WatchSignalRelayError'
  }
}

const REPLY_SUBTYPES = new Set(['thread_broadcast', 'file_share', 'bot_message', 'me_message'])
const DEFAULT_RELAY_TIMEOUT_MS = 2_000
const RELAY_RETRY_DELAY_MS = 250

/** Claim each Slack event once across the bot instances in this process. */
export function createWatchEventDeduper(maxEntries = 2_000, ttlMs = 60_000): WatchEventDeduper {
  const expiresAtById = new Map<string, number>()
  return eventId => {
    const now = Date.now()
    const expiresAt = expiresAtById.get(eventId)
    if (expiresAt !== undefined && expiresAt > now) return false
    expiresAtById.delete(eventId)
    expiresAtById.set(eventId, now + ttlMs)
    if (expiresAtById.size > maxEntries) {
      const oldest = expiresAtById.keys().next()
      if (!oldest.done) expiresAtById.delete(oldest.value)
    }
    return true
  }
}

function isSlackChannel(value: unknown): value is string {
  return typeof value === 'string' && /^[CGD][A-Z0-9]+$/i.test(value)
}

function isSlackTimestamp(value: unknown): value is string {
  return typeof value === 'string' && /^\d+\.\d+$/.test(value)
}

/** Map accepted Slack events to pointers without forwarding webhook content. */
export function mapSlackWebhookToWatchSignals(
  rawPayload: unknown,
  options: WatchMappingOptions = {}
): WatchSignalPayload[] {
  if (!isJsonObject(rawPayload) || rawPayload.type !== 'event_callback') return []
  const event = rawPayload.event
  if (!isJsonObject(event)) return []

  const botProfile = isJsonObject(event.bot_profile) ? event.bot_profile : undefined
  const ignoredBotUserIds = options.ignoredWatchBotUserIds?.()
  if ([event.user, botProfile?.user_id].some(userId =>
    typeof userId === 'string' && (userId === options.botUserId || ignoredBotUserIds?.has(userId))
  )) return []

  if (event.type === 'message') {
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

  if (event.type === 'reaction_added') {
    if (isUnverifiedSlackConnectReaction(rawPayload, event)) return []
    const { item } = event
    if (!isJsonObject(item) || item.type !== 'message') return []
    if (!isSlackChannel(item.channel) || !isSlackTimestamp(item.ts)) return []
    // The target matches parent reactions (item.ts === thread_ts). Reactions leave the reply cursor alone.
    return [{
      kind: 'slack.reaction_added',
      resource_key: `slack:thread:${item.channel.toUpperCase()}:${item.ts}`,
      debounce_seconds: 5
    }]
  }

  return []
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
  if (eventId && config.watchEventDeduper && !config.watchEventDeduper(eventId)) return 0

  const fetchFn = config.fetch ?? fetch
  const url = `${config.apiUrl.replace(/\/+$/, '')}/api/internal/watch/signals`
  const headers: Record<string, string> = { 'content-type': 'application/json' }
  if (config.apiKey) headers.authorization = `Bearer ${config.apiKey}`
  const timeoutMs = config.timeoutMs ?? DEFAULT_RELAY_TIMEOUT_MS

  let relayed = 0
  for (const signal of signals) {
    const body = JSON.stringify(signal)
    for (let attempt = 0; attempt < 2; attempt++) {
      if (attempt > 0) await new Promise(resolve => setTimeout(resolve, RELAY_RETRY_DELAY_MS))
      let response: Response
      try {
        response = await fetchFn(url, { method: 'POST', headers, body, signal: AbortSignal.timeout(timeoutMs) })
      } catch (error) {
        if (attempt === 0) continue
        throw new WatchSignalRelayError(`watch signal relay network error: ${errorMessage(error)}`)
      }
      if (response.ok) {
        relayed++
        break
      }
      const { status } = response
      if (status >= 400 && status < 500 && status !== 429) {
        config.logger?.warn('slackbotv2_watch_signal_relay_rejected', { status, slack_event_id: eventId })
        break
      }
      if (attempt === 0 && (status === 429 || status >= 500)) continue
      throw new WatchSignalRelayError(`watch signal relay returned HTTP ${status}`, status)
    }
  }
  return relayed
}
