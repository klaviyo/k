---
name: getting-set-up
description: "Get a user connected when their request needs a personal account they have not linked yet, using `tools.centaur_console.setup_status()`. Use when a request needs Runlayer (the user's GitHub, Linear and other external tools) or another personal OAuth app, when a tool fails with an auth or 'not connected' error, when the user says they have finished connecting, or when they ask what they still need to set up."
---

# Getting a user set up

A person should never have to learn what to connect by watching something fail. When their request needs a connection they do not have, tell them in a few lines, give them a link, and pick the request back up when they return. Keep it short. The goal is that setup feels like one small step, not a project.

## Check

```js
const { ready, missing, connections } = await tools.centaur_console.setup_status();
```

- `connections` is every account the user can connect themselves, each with a `state`: `connected`, `reconnect` (the stored login stopped working) or `not_connected`.
- `missing` is the ones that are not `connected`, each with a `start_url`.
- Run it once, before starting work that needs a personal connection. Do not run it for requests that need none, such as a question you can answer directly.

Decide what this request needs. Work on the user's GitHub, Linear or other external tools goes through Runlayer, so it needs the `runlayer` connection. Ignore anything in `missing` that this request does not use.

## If nothing the request needs is missing

Do the work. Do not mention setup.

## If something is missing

Do not start the work. Reply with only this:

1. One friendly line: you would be glad to do it and need one quick thing first.
2. One link for each missing connection the request needs, labelled by the action: `<start_url|Connect Runlayer>`. Use the `start_url` exactly as returned; never build or guess a link. Say "Reconnect" when the state is `reconnect`.
3. One line asking them to tell you when they are done.

Example:

> I'd love to get that started for you. I just need you to set up one quick thing first.
>
> <https://console.example.com/oauth/runlayer/start|Connect Runlayer>
>
> Tell me when you're done and I'll pick up where we left off.

Rules for the reply:

- No more than one line per connection. Do not explain what Runlayer or OAuth is unless the user asks.
- Do not mention signing in to Console. The link signs them in on the way if they need it.
- Do not list connections the request does not need, and do not turn this into a checklist of everything that could be set up.

### Buttons

When this session can render a Slack card (the session context includes the "Slack card (generative UI)" note), use a button for each link instead of the inline link. Keep the two short lines as normal text and add one card that holds only the buttons, one `LinkButton` per missing connection:

````
```json-render
{"root":"card","elements":{"card":{"type":"Card","props":{},"children":["actions"]},"actions":{"type":"Actions","props":{},"children":["runlayer"]},"runlayer":{"type":"LinkButton","props":{"label":"Connect Runlayer","url":"<start_url from setup_status>"}}}}
```
````

- The card is posted after your text, so write the text to read well on its own: the friendly line, then "Use the button below, then tell me when you're done."
- This is the one case where a card is right for something that is not a table or chart. Put nothing else in it.
- Use the `start_url` exactly as returned. An invalid card is dropped, so if you are not sure the session renders cards, use the inline link form instead; never send both.
- When the session cannot render cards, use the inline link form above.

## Things the user cannot fix

Some blockers are not theirs to fix: a channel's or a shared account's credential is failing, or the account they need is not in `connections` at all. Add one sentence, separate from the links:

> One thing I can't fix from here: this channel's GitHub access is returning 401. Ask a Console admin to repair it.

Say who to ask and give the exact error. Do not suggest workarounds that share credentials or make private things public. If there is something they can do themselves instead, such as running it as a personal task in a DM, offer that in one more sentence.

## When they come back

When the user says they are done, or sends their next message, run `setup_status()` again.

- Connected: say so in a few words and carry on with the original request. Do not ask them to repeat it.
- Still missing: say it has not come through yet, in one line, and give the link again. Do not repeat the whole message.

## If they ask what is left to set up

Run `setup_status()` and answer with two short lists: what is connected, and what is not, with a link for each one that is not. This is the only time to show connections beyond what a request needs.
