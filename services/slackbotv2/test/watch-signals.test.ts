import { describe, expect, it, mock, spyOn } from 'bun:test'
import { createHmac } from 'node:crypto'
import { createMemoryState } from '@chat-adapter/state-memory'
import { createSlackbotV2, type SlackbotV2Options } from '../src'
import { noopLogger } from '../src/utils'
import {
  createWatchEventDeduper,
  mapSlackWebhookToWatchSignals,
  relaySlackWatchSignals,
  WatchSignalRelayError,
  type WatchSignalPayload
} from '../src/watch-signals'

const API_URL = 'http://api-rs.test'
const API_KEY = 'test-api-key'
const SIGNING_SECRET = 'test-signing-secret'
const BOT_USER_ID = 'UCENTAUR'
const MANAGED_BOT_USER_ID = 'UMANAGED'
const TEAM_ID = 'THOME'
const CHANNEL = 'C123ABC'
const THREAD_TS = '1700000000.123456'
const REPLY_TS = '1700000001.000001'
const REACTION_TS = '1700000002.000001'

const message = {
  type: 'message',
  channel: CHANNEL,
  thread_ts: THREAD_TS,
  ts: REPLY_TS,
  user: 'UHUMAN',
  text: 'Reply content',
  username: 'Sender name',
  channel_name: 'Channel name'
}
const reaction = {
  type: 'reaction_added',
  user: 'UHUMAN',
  item: { type: 'message', channel: CHANNEL.toLowerCase(), ts: THREAD_TS },
  event_ts: REACTION_TS,
  reaction: 'eyes'
}
const messageSignal: WatchSignalPayload = {
  kind: 'slack.message',
  resource_key: `slack:thread:${CHANNEL}:${THREAD_TS}`,
  origin_thread_key: `slack:${CHANNEL}:${THREAD_TS}`,
  cursor: REPLY_TS,
  debounce_seconds: 5
}

function envelope(event: Record<string, unknown>) {
  return { type: 'event_callback', team_id: TEAM_ID, event_id: 'EvTEST', event }
}

function signedRequest(event: Record<string, unknown> = reaction, envelopeFields = {}) {
  const timestamp = String(Math.floor(Date.now() / 1000))
  const body = JSON.stringify({ ...envelope(event), ...envelopeFields })
  const signature = createHmac('sha256', SIGNING_SECRET).update(`v0:${timestamp}:${body}`).digest('hex')
  return new Request('http://slackbot.test/api/webhooks/slack', {
    method: 'POST',
    headers: {
      'content-type': 'application/json',
      'x-slack-request-timestamp': timestamp,
      'x-slack-signature': `v0=${signature}`
    },
    body
  })
}

function createTestBot(fetch: SlackbotV2Options['fetch'], options: Partial<SlackbotV2Options> = {}) {
  return createSlackbotV2({
    apiUrl: API_URL,
    apiKey: API_KEY,
    botToken: 'test-bot-token',
    botUserId: BOT_USER_ID,
    signingSecret: SIGNING_SECRET,
    state: createMemoryState(),
    recoverRenderObligationsOnStart: false,
    watchSignals: true,
    fetch,
    ...options
  })
}

describe('mapSlackWebhookToWatchSignals', () => {
  it.each([undefined, 'file_share', 'thread_broadcast', 'me_message', 'bot_message'])(
    'emits only pointers for a thread reply with subtype %s',
    subtype => {
      const event = subtype === 'bot_message'
        ? { ...message, subtype, user: undefined, bot_profile: { user_id: 'UOTHERBOT', name: 'Deploy bot' } }
        : { ...message, subtype }
      expect(mapSlackWebhookToWatchSignals(envelope(event), { botUserId: BOT_USER_ID })).toEqual([messageSignal])
    }
  )

  it('ignores messages authored by the receiving bot', () => {
    const options = { botUserId: BOT_USER_ID }
    expect(mapSlackWebhookToWatchSignals(envelope({ ...message, user: BOT_USER_ID }), options)).toEqual([])
    expect(mapSlackWebhookToWatchSignals(envelope({
      ...message, subtype: 'bot_message', user: undefined, bot_profile: { user_id: BOT_USER_ID }
    }), options)).toEqual([])
  })

  it('ignores all Centaur bots while allowing third-party bots', () => {
    const options = { ignoredWatchBotUserIds: () => new Set([BOT_USER_ID, MANAGED_BOT_USER_ID]) }
    expect(mapSlackWebhookToWatchSignals(envelope({ ...message, user: MANAGED_BOT_USER_ID }), options)).toEqual([])
    expect(mapSlackWebhookToWatchSignals(envelope({
      ...message, subtype: 'bot_message', bot_profile: { user_id: BOT_USER_ID }
    }), options)).toEqual([])
    expect(mapSlackWebhookToWatchSignals(envelope({
      ...message, subtype: 'bot_message', bot_profile: { user_id: 'UOTHERBOT' }
    }), options)).toEqual([messageSignal])
  })

  it('namespaces the originating thread key for a managed bot', () => {
    expect(mapSlackWebhookToWatchSignals(envelope(message), { botSlug: 'managed' })).toEqual([{
      ...messageSignal,
      origin_thread_key: `slack:bot:managed:${CHANNEL}:${THREAD_TS}`
    }])
  })

  it.each([
    ['missing parent', { thread_ts: undefined }],
    ['top-level message', { thread_ts: REPLY_TS }],
    ['edit', { subtype: 'message_changed' }],
    ['delete', { subtype: 'message_deleted' }],
    ['channel join', { subtype: 'channel_join' }],
    ['invalid channel', { channel: 'channel name' }],
    ['invalid parent timestamp', { thread_ts: 'untrusted text' }],
    ['invalid reply timestamp', { ts: 'untrusted text' }]
  ])('ignores a message with %s', (_label, overrides) => {
    expect(mapSlackWebhookToWatchSignals(envelope({ ...message, ...overrides }))).toEqual([])
  })

  it('ignores other envelope and event types', () => {
    expect(mapSlackWebhookToWatchSignals({ type: 'url_verification', event: message })).toEqual([])
    expect(mapSlackWebhookToWatchSignals(envelope({ ...message, type: 'app_mention' }))).toEqual([])
    expect(mapSlackWebhookToWatchSignals(null)).toEqual([])
  })

  it('uses the reacted-to message timestamp as the key and leaves the cursor unset', () => {
    expect(mapSlackWebhookToWatchSignals(envelope(reaction))).toEqual([{
      kind: 'slack.reaction_added',
      resource_key: `slack:thread:${CHANNEL}:${THREAD_TS}`,
      debounce_seconds: 5
    }])
  })

  it('ignores self-reactions, unsupported item types and invalid reaction pointers', () => {
    expect(mapSlackWebhookToWatchSignals(envelope({ ...reaction, user: BOT_USER_ID }), { botUserId: BOT_USER_ID })).toEqual([])
    expect(mapSlackWebhookToWatchSignals(envelope({ ...reaction, item: { ...reaction.item, type: 'file' } }))).toEqual([])
    expect(mapSlackWebhookToWatchSignals(envelope({ ...reaction, item: { ...reaction.item, channel: '' } }))).toEqual([])
    expect(mapSlackWebhookToWatchSignals(envelope({ ...reaction, item: { ...reaction.item, ts: '' } }))).toEqual([])
  })
})

describe('createWatchEventDeduper', () => {
  it('expires claims and evicts the oldest entry at capacity', () => {
    let now = 100
    const clock = spyOn(Date, 'now').mockImplementation(() => now)
    try {
      const claim = createWatchEventDeduper(2, 60)
      expect(claim('Ev1')).toBe(true)
      expect(claim('Ev1')).toBe(false)
      expect(claim('Ev2')).toBe(true)
      expect(claim('Ev3')).toBe(true)
      expect(claim('Ev1')).toBe(true)
      now += 60
      expect(claim('Ev1')).toBe(true)
    } finally {
      clock.mockRestore()
    }
  })
})

describe('relaySlackWatchSignals', () => {
  it('skips invalid JSON and non-event callbacks', async () => {
    const fetch = mock(async () => new Response(null, { status: 204 }))
    const config = { apiUrl: API_URL, fetch }
    expect(await relaySlackWatchSignals('{', config)).toBe(0)
    expect(await relaySlackWatchSignals(JSON.stringify({ type: 'url_verification' }), config)).toBe(0)
    expect(fetch).not.toHaveBeenCalled()
  })

  it('retries a timeout once before reporting the relay error', async () => {
    const fetch = mock<NonNullable<SlackbotV2Options['fetch']>>(async (_url, init) =>
      new Promise((_resolve, reject) => {
        const signal = init?.signal
        signal?.addEventListener('abort', () => reject(signal.reason), { once: true })
      }))
    await expect(relaySlackWatchSignals(JSON.stringify(envelope(message)), {
      apiUrl: API_URL, fetch, timeoutMs: 10
    })).rejects.toMatchObject({ name: WatchSignalRelayError.name })
    expect(fetch).toHaveBeenCalledTimes(2)
  })

  it.each([429, 500])('delivers the signal after a transient HTTP %i', async status => {
    const fetch = mock(async () => new Response(null, { status: 204 }))
      .mockResolvedValueOnce(new Response(null, { status }))
    expect(await relaySlackWatchSignals(JSON.stringify(envelope(message)), { apiUrl: API_URL, fetch })).toBe(1)
    expect(fetch).toHaveBeenCalledTimes(2)
  })
})

describe('Slack watch signal webhook', () => {
  it('rejects an invalid signature before relaying', async () => {
    const fetch = mock(async () => new Response(null, { status: 204 }))
    const { app } = createTestBot(fetch)
    const request = signedRequest(message)
    request.headers.set('x-slack-signature', 'v0=0')
    expect((await app.fetch(request)).status).toBe(401)
    expect(fetch).not.toHaveBeenCalled()
  })

  it('drops a signed event from an unallowlisted Slack Connect org before relaying', async () => {
    const fetch = mock(async () => new Response(null, { status: 204 }))
    const { app } = createTestBot(fetch, { allowedExternalTeamIds: ['TALLOWED'] })
    const response = await app.fetch(signedRequest({ ...message, user_team: 'TEXTERNAL' }))
    expect(response.status).toBe(200)
    expect(fetch).not.toHaveBeenCalled()
  })

  it('dispatches chat and acknowledges Slack while the tracked relay is pending', async () => {
    const relayStarted = Promise.withResolvers<Request>()
    const relayResponse = Promise.withResolvers<Response>()
    const fetch = mock<NonNullable<SlackbotV2Options['fetch']>>((input, init) => {
      if (fetch.mock.calls.length === 1) {
        relayStarted.resolve(new Request(input, init))
        return relayResponse.promise
      }
      return Promise.resolve(new Response(null, { status: 503 }))
    })
    const warn = mock(noopLogger.warn)
    const { app, chat, drain } = createTestBot(fetch, { apiUrl: `${API_URL}/`, logger: { ...noopLogger, warn } })
    const dispatch = spyOn(chat.webhooks, 'slack')
    const waitUntil = mock((_promise: Promise<unknown>) => {})
    try {
      const response = await app.fetch(signedRequest(message), undefined, {
        props: {}, waitUntil, passThroughOnException: () => {}
      })
      expect(response.status).toBe(200)
      expect(dispatch).toHaveBeenCalledTimes(1)
      expect(dispatch.mock.invocationCallOrder[0]!).toBeLessThan(fetch.mock.invocationCallOrder[0]!)
      expect(waitUntil).toHaveBeenCalled()
      expect(await drain(0)).toBe(1)
      const request = await relayStarted.promise
      expect(request.url).toBe(`${API_URL}/api/internal/watch/signals`)
      expect(request.method).toBe('POST')
      expect(request.headers.get('authorization')).toBe(`Bearer ${API_KEY}`)
      expect(request.headers.get('content-type')).toBe('application/json')
      expect(await request.json()).toEqual(messageSignal)
    } finally {
      relayResponse.resolve(new Response(null, { status: 503 }))
    }
    expect(await drain(1_000)).toBe(0)
    expect(fetch).toHaveBeenCalledTimes(2)
    expect(warn).toHaveBeenCalledWith('slackbotv2_watch_signal_relay_failed', expect.objectContaining({ status: 503 }))
  })

  it.each([400, 401, 403, 404, 422])(
    'logs HTTP %i from api-rs without retrying',
    async status => {
      const fetch = mock(async () => new Response(null, { status }))
      const warn = mock(noopLogger.warn)
      const { app, drain } = createTestBot(fetch, { logger: { ...noopLogger, warn } })
      expect((await app.fetch(signedRequest())).status).toBe(200)
      expect(await drain(1_000)).toBe(0)
      expect(fetch).toHaveBeenCalledTimes(1)
      expect(warn).toHaveBeenCalledWith('slackbotv2_watch_signal_relay_rejected', { status, slack_event_id: 'EvTEST' })
    }
  )

  it('retries a network failure in the background and logs the final failure', async () => {
    const fetch = mock(async () => { throw new Error('network unavailable') })
    const warn = mock(noopLogger.warn)
    const { app, drain } = createTestBot(fetch, { logger: { ...noopLogger, warn } })
    expect((await app.fetch(signedRequest())).status).toBe(200)
    expect(await drain(1_000)).toBe(0)
    expect(fetch).toHaveBeenCalledTimes(2)
    expect(warn).toHaveBeenCalledWith('slackbotv2_watch_signal_relay_failed', expect.objectContaining({
      error: 'watch signal relay network error: network unavailable'
    }))
  })

  it('starts the relay only when chat accepts the webhook', async () => {
    const fetch = mock(async () => new Response(null, { status: 204 }))
    const { app, chat, drain } = createTestBot(fetch)
    spyOn(chat.webhooks, 'slack').mockResolvedValueOnce(new Response(null, { status: 403 }))
    expect((await app.fetch(signedRequest())).status).toBe(403)
    expect(await drain(1_000)).toBe(0)
    expect(fetch).not.toHaveBeenCalled()
  })

  it('deduplicates shared event IDs across bot instances and Slack redeliveries', async () => {
    const fetch = mock(async () => new Response(null, { status: 204 }))
    const watchEventDeduper = createWatchEventDeduper()
    const defaultBot = createTestBot(fetch, { watchEventDeduper })
    const namedBot = createTestBot(fetch, { watchEventDeduper, botSlug: 'managed', botUserId: MANAGED_BOT_USER_ID })
    const responses = await Promise.all([
      defaultBot.app.fetch(signedRequest(message)),
      namedBot.app.fetch(signedRequest(message))
    ])
    expect(responses.map(response => response.status)).toEqual([200, 200])
    const retry = signedRequest(message)
    retry.headers.set('x-slack-retry-num', '1')
    expect((await defaultBot.app.fetch(retry)).status).toBe(200)
    expect(await defaultBot.drain(1_000)).toBe(0)
    expect(await namedBot.drain(1_000)).toBe(0)
    expect(fetch).toHaveBeenCalledTimes(1)
  })

  it.each([
    ['unknown actor team', {}, false],
    ['local actor team', { user_team: TEAM_ID }, true],
    ['allowlisted actor team', { team: 'TALLOWED' }, true],
    ['unallowlisted actor team', { source_team: 'TEXTERNAL' }, false]
  ])('acknowledges a Slack Connect reaction with %s and enforces the relay gate', async (_label, actor, relays) => {
    const fetch = mock(async () => new Response(null, { status: 204 }))
    const { app, drain } = createTestBot(fetch, { allowedExternalTeamIds: ['TALLOWED'] })
    const response = await app.fetch(signedRequest({ ...reaction, ...actor }, {
      is_ext_shared_channel: true,
      authorizations: [{ team_id: TEAM_ID, user_id: BOT_USER_ID, is_bot: true }]
    }))
    expect(response.status).toBe(200)
    expect(await drain(1_000)).toBe(0)
    expect(fetch).toHaveBeenCalledTimes(relays ? 1 : 0)
  })

  it('skips relaying when watch signals are disabled', async () => {
    const fetch = mock(async () => new Response(null, { status: 204 }))
    const { app, drain } = createTestBot(fetch, { watchSignals: false })
    expect((await app.fetch(signedRequest())).status).toBe(200)
    expect(fetch).not.toHaveBeenCalled()
    expect(await drain(1_000)).toBe(0)
  })
})
