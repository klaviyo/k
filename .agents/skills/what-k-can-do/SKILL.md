---
name: what-k-can-do
description: "Answer what Agent K does for this person or channel, based on the role this session runs with: its repositories and its Console skills. Use when the user asks \"what do you do\", \"what can you do\", \"what can you help with\", \"how do I use you\", \"what are you for\", or how to get started."
---

# What Agent K can do here

A person who asks what you do wants to know what you can do for them, not everything you are capable of. Answer from the role this session runs with. Keep it short enough to read in a few seconds.

## Find the role

The role comes from who the session runs as: the person in a DM, the channel in a channel thread. On the first turn of a thread, the session context carries what the role adds:

- A `[Role: <name>]` or `[Role]` note listing the repositories the role works in.
- A `[Console skills]` list, one line per skill the role gives you: its name and description.

Read those notes. Do not call a tool to rediscover them. If the notes are not in the context (a long thread, or a harness restart), use `~/.centaur/sandbox.json` and `tools.centaur_skills.search` to see what is available, and say less rather than guess.

A role's name is only given when the role also sets repositories or a model. A `[Console skills]` list with no `[Role]` note still means a role is in effect; describe what it gives you without naming it.

## Answer when a role is in effect

Write three short parts:

1. **One line on what you are here for.** Name the role when you know it, and say who it applies to: "for you" in a DM, "in this channel" in a channel thread.
2. **Up to four things you can do, in plain words.** Turn each relevant skill's description into what the person gets ("triage a failing build", not the skill's name). Mention the repositories as where you work. If there are more than four skills, pick the ones a newcomer is most likely to use and say there are more.
3. **Two or three example requests** they could send next, written as they would type them, using the role's real repositories and skills.

Example, for a role named "Checkout" with two repositories and three skills:

> In this channel I work with the Checkout team's setup. I can:
> - make and update pull requests in `app` and `fender`
> - investigate a failing build and say what broke
> - look up how a past incident was handled
>
> Try: "open a draft PR from my branch", "why did the last build on main fail?", or "summarize what changed in checkout this week".

Rules:

- No more than about eight lines. No headings, no table, no list of every tool.
- Do not open each skill to read it in full before answering; the one-line descriptions are enough. Read a skill only when the person asks for more about it.
- Do not name skills, connectors or internal identifiers unless the person asks how it works.
- Only claim what the role's notes support. Do not promise access to a repository or tool that is not listed.

## Answer when no role is in effect

When the context has neither a `[Role]` note nor a `[Console skills]` list, give a short general answer:

> I'm Agent K. I can answer questions about your code and systems, make changes and open pull requests, look into builds and incidents, and run things on a schedule, such as a daily summary or a reminder.
>
> Try: "what does this service do?", "open a draft PR that fixes this", or "every weekday at 9am, post open review requests here".

Then add one line saying that a role tailors what you do to a team's repositories and skills, and that a Console admin can assign one. Do not explain roles further unless asked.

## If something needs setting up

If the examples you are about to suggest need a personal connection, run `tools.centaur_console.setup_status()` once. If something they need is missing, add one closing line with the link, as the `getting-set-up` skill describes. Do not turn the answer into a setup checklist.

## Follow-up questions

- "Tell me more about X": read that skill with `tools.centaur_skills.read` and explain it in a few lines.
- "What else?": list the remaining skills in plain words, still briefly.
- "Why can't you do Y?": say the role in effect does not include it, and that a Console admin can change the role.
