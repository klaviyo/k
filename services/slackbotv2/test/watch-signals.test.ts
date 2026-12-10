import { describe, expect, it, mock } from 'bun:test'
import { createHmac } from 'node:crypto'
import { createMemoryState } from '@chat-adapter/state-memory'
import { createSlackbotV2, type SlackbotV2Options } from '../src'
import {
  mapSlackWebhookToWatchSignals,
  relaySlackWatchSignals,
  WatchSignalRelayError,
  type WatchSignalPayload
} from '../src/watch-signals'

const API_URL = 'http://api-rs.test'
const API_KEY = 'test-api-key'
const SIGNING_SECRET = 'test-signing-secret'
const BOT_USER_ID = 'UCENTAUR'
const TEAM_ID = 'THOME'
const CHANNEL = 'C123ABC'
const THREAD_TS = '1700000000.123456'
const REPLY_TS = '1700000001.000001'
const REACTION_TS = '1700000002.000001'

const message = {
  type: 'message',
  channel: CHANNEL.toLowerCase(),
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
  cursor: REPLY_TS,
  debounce_seconds: 5
}

function envelope(event: Record<string, unknown>) {
  return { type: 'event_callback', team_id: TEAM_ID, event_id: 'EvTEST', event }
}

function signedRequest(event: Record<string, unknown> = reaction) {
  const timestamp = String(Math.floor(Date.now() / 1000))
  const body = JSON.stringify(envelope(event))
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

  it('uses the reacted-to message timestamp as the key and the event timestamp as the cursor', () => {
    expect(mapSlackWebhookToWatchSignals(envelope(reaction))).toEqual([{
      kind: 'slack.reaction_added',
      resource_key: `slack:thread:${CHANNEL}:${THREAD_TS}`,
      cursor: REACTION_TS,
      debounce_seconds: 5
    }])
  })

  it('ignores self-reactions, unsupported item types and invalid reaction pointers', () => {
    expect(mapSlackWebhookToWatchSignals(envelope({ ...reaction, user: BOT_USER_ID }), { botUserId: BOT_USER_ID })).toEqual([])
    expect(mapSlackWebhookToWatchSignals(envelope({ ...reaction, item: { ...reaction.item, type: 'file' } }))).toEqual([])
    expect(mapSlackWebhookToWatchSignals(envelope({ ...reaction, item: { ...reaction.item, channel: '' } }))).toEqual([])
    expect(mapSlackWebhookToWatchSignals(envelope({ ...reaction, item: { ...reaction.item, ts: '' } }))).toEqual([])
    expect(mapSlackWebhookToWatchSignals(envelope({ ...reaction, event_ts: undefined }))).toEqual([])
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

  it('maps a timeout to a retryable 502 relay error', async () => {
    const fetch: NonNullable<SlackbotV2Options['fetch']> = async (_url, init) =>
      new Promise((_resolve, reject) => {
        const signal = init?.signal
        signal?.addEventListener('abort', () => reject(signal.reason), { once: true })
      })
    await expect(relaySlackWatchSignals(JSON.stringify(envelope(message)), {
      apiUrl: API_URL, fetch, timeoutMs: 10
    })).rejects.toMatchObject({ name: WatchSignalRelayError.name, status: 502 })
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

  it('posts the authorized signal and waits for api-rs before acknowledging Slack', async () => {
    const relayStarted = Promise.withResolvers<Request>()
    const relayResponse = Promise.withResolvers<Response>()
    const fetch = mock<NonNullable<SlackbotV2Options['fetch']>>((input, init) => {
      relayStarted.resolve(new Request(input, init))
      return relayResponse.promise
    })
    const { app, drain } = createTestBot(fetch, { apiUrl: `${API_URL}/` })
    let acknowledged = false
    const webhook = Promise.resolve(app.fetch(signedRequest(message))).then(response => {
      acknowledged = true
      return response
    })
    const request = await Promise.race([
      relayStarted.promise,
      webhook.then(() => { throw new Error('Slack was acknowledged before the relay started') })
    ])
    try {
      expect(request.url).toBe(`${API_URL}/api/internal/watch/signals`)
      expect(request.method).toBe('POST')
      expect(request.headers.get('authorization')).toBe(`Bearer ${API_KEY}`)
      expect(request.headers.get('content-type')).toBe('application/json')
      expect(await request.json()).toEqual(messageSignal)
      expect(acknowledged).toBe(false)
    } finally {
      relayResponse.resolve(new Response(null, { status: 204 }))
    }
    expect((await webhook).status).toBe(200)
    expect(fetch).toHaveBeenCalledTimes(1)
    expect(await drain(1_000)).toBe(0)
  })

  it.each([[503, 503], [500, 502], [401, 502]])(
    'returns HTTP %i from api-rs to Slack as %i',
    async (upstreamStatus, expectedStatus) => {
      const fetch = mock(async () => new Response(null, { status: upstreamStatus }))
      const { app } = createTestBot(fetch)
      expect((await app.fetch(signedRequest())).status).toBe(expectedStatus)
      expect(fetch).toHaveBeenCalledTimes(1)
    }
  )

  it('returns HTTP 502 on a network failure', async () => {
    const fetch = mock(async () => { throw new Error('network unavailable') })
    const { app } = createTestBot(fetch)
    expect((await app.fetch(signedRequest())).status).toBe(502)
    expect(fetch).toHaveBeenCalledTimes(1)
  })

  it('skips relaying when watch signals are disabled', async () => {
    const fetch = mock(async () => new Response(null, { status: 204 }))
    const { app, drain } = createTestBot(fetch, { watchSignals: false })
    expect((await app.fetch(signedRequest())).status).toBe(200)
    expect(fetch).not.toHaveBeenCalled()
    expect(await drain(1_000)).toBe(0)
  })
})
