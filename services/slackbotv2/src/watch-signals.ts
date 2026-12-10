import type { InboundWatchSignal, SlackWatchSignalKind } from '@centaur/watch-events'
import type { SlackbotV2Fetch } from './types'
import { errorMessage, isJsonObject } from './utils'

export type { SlackWatchSignalKind }
export type WatchSignalPayload = InboundWatchSignal<SlackWatchSignalKind>

export type WatchRelayConfig = {
  apiUrl: string
  apiKey?: string
  botUserId?: string
  fetch?: SlackbotV2Fetch
  timeoutMs?: number
}

export class WatchSignalRelayError extends Error {
  constructor(message: string, readonly status: 502 | 503 = 502) {
    super(message)
    this.name = 'WatchSignalRelayError'
  }
}

const REPLY_SUBTYPES = new Set(['thread_broadcast', 'file_share', 'bot_message', 'me_message'])
const DEFAULT_RELAY_TIMEOUT_MS = 2_000

function isSlackChannel(value: unknown): value is string {
  return typeof value === 'string' && /^[CGD][A-Z0-9]+$/i.test(value)
}

function isSlackTimestamp(value: unknown): value is string {
  return typeof value === 'string' && /^\d+\.\d+$/.test(value)
}

/** Map accepted Slack events to pointers without forwarding webhook content. */
export function mapSlackWebhookToWatchSignals(
  rawPayload: unknown,
  options?: { botUserId?: string }
): WatchSignalPayload[] {
  if (!isJsonObject(rawPayload) || rawPayload.type !== 'event_callback') return []
  const event = rawPayload.event
  if (!isJsonObject(event)) return []

  const botUserId = options?.botUserId
  const botProfile = isJsonObject(event.bot_profile) ? event.bot_profile : undefined
  if (botUserId && (event.user === botUserId || botProfile?.user_id === botUserId)) return []

  if (event.type === 'message') {
    const { channel, subtype, thread_ts: threadTs, ts } = event
    if (subtype !== undefined && (typeof subtype !== 'string' || !REPLY_SUBTYPES.has(subtype))) return []
    if (!isSlackChannel(channel) || !isSlackTimestamp(threadTs) || !isSlackTimestamp(ts) || ts === threadTs) return []
    return [{
      kind: 'slack.message',
      resource_key: `slack:thread:${channel.toUpperCase()}:${threadTs}`,
      cursor: ts,
      debounce_seconds: 5
    }]
  }

  if (event.type === 'reaction_added') {
    const { item, event_ts: eventTs } = event
    if (!isJsonObject(item) || item.type !== 'message') return []
    if (!isSlackChannel(item.channel) || !isSlackTimestamp(item.ts) || !isSlackTimestamp(eventTs)) return []
    return [{
      kind: 'slack.reaction_added',
      resource_key: `slack:thread:${item.channel.toUpperCase()}:${item.ts}`,
      cursor: eventTs,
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

  const signals = mapSlackWebhookToWatchSignals(payload, config)
  if (signals.length === 0) return 0

  const fetchFn = config.fetch ?? fetch
  const url = `${config.apiUrl.replace(/\/+$/, '')}/api/internal/watch/signals`
  const headers: Record<string, string> = { 'content-type': 'application/json' }
  if (config.apiKey) headers.authorization = `Bearer ${config.apiKey}`
  const timeoutMs = config.timeoutMs ?? DEFAULT_RELAY_TIMEOUT_MS

  for (const signal of signals) {
    let response: Response
    try {
      response = await fetchFn(url, {
        method: 'POST',
        headers,
        body: JSON.stringify(signal),
        signal: AbortSignal.timeout(timeoutMs)
      })
    } catch (error) {
      throw new WatchSignalRelayError(`watch signal relay network error: ${errorMessage(error)}`)
    }
    if (!response.ok) {
      throw new WatchSignalRelayError(
        `watch signal relay returned HTTP ${response.status}`,
        response.status === 503 ? 503 : 502
      )
    }
  }
  return signals.length
}
