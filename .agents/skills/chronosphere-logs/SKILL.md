---
name: chronosphere-logs
description: "Read Agent K's own runtime logs in Chronosphere through the requester's personal Runlayer connection (`tools.runlayer`). Use when investigating an Agent K thread, session, Slack/Linear/GitHub reply, tool call, sandbox, Code Mode execution, or api-rs behavior, such as 'why did K post this', 'which session sent this message', 'why did this turn fail', or 'what did this turn do'. Replaces the `vlogs`/`vmetrics` steps in `centaur-observability` when VictoriaLogs is not deployed."
---

# Chronosphere logs

Agent K runs in the `agent-k` namespace of the `agent-k-dev` cluster. Pod stdout and stderr ship via Filebeat and dev Logstash into Chronosphere Logs. VictoriaLogs (`vlogs`) and VictoriaMetrics (`vmetrics`) are not deployed there, so inspect Agent K's runtime logs in Chronosphere instead.

## Access

Use the requester's personal Runlayer connection through the `runlayer` Code Mode connector (`tools.runlayer`). Calls run as the person who prompted the turn, so they only work when that user has both Runlayer (in Agent K Console **Integrations**) and Chronosphere (inside Runlayer) connected. If Runlayer returns an auth error or `connect_url`, return that link directly to the user; if Runlayer is not connected yet, return the `runlayer` app's `start_url` from `tools.centaur_console.oauth_apps({})`.

1. Find the exact Chronosphere tool names:

```js
return await tools.runlayer.search({ query: "chronosphere query logs range" });
```

   Tool names look like `chronosphe_<action>__<hash>`. Copy the exact name returned.

2. Invoke searched catalog tools via Runlayer's `execute_tool` dispatcher (or `tools.runlayer.batch` to run multiple queries inside one MCP session):

```js
return await tools.runlayer.call({
  name: "execute_tool",
  arguments: {
    tool_name: "<exact_name_from_search>",
    arguments: {
      query: 'kubernetes.namespace = "agent-k" | project _timestamp, service, payload | limit 50',
      start: "2026-12-11T15:00:00Z",
      end: "2026-12-11T16:00:00Z",
      limit: 50,
    },
  },
});
```

Useful Chronosphere tools:

- `query_logs_range`: rows of logs (`query`, `start`, `end` in RFC 3339, `limit`).
- `get_log_histogram`: counts over time, with `group_by` (for example `["service"]`).
- `list_log_field_values`: distinct values for one field.

Each tool result contains two content items: a Chronosphere explorer link first, then the JSON rows. Inspect **every** item in `result.content` — reading only `content[0]` makes every query look empty.

*(In a classic sandbox without Code Mode, the equivalent CLI commands are `runlayer search "chronosphere query logs range"` and `runlayer call execute_tool '{"tool_name":"<name>","arguments":{...}}'`.)*

## What's in the logs

All Agent K components run in `kubernetes.namespace = "agent-k"`. The `service` (or `service_name`) field identifies the container:

| `service` | What it logs |
| --- | --- |
| `slackbotv2` | Slack webhooks, handoffs, session create/append/execute, and renders |
| `linearbot` | Linear webhooks, agent session handoffs, comments, and watch signals |
| `githubbot` | GitHub webhooks, PR/issue mentions, reviews, and watch signals |
| `api-rs` | Control plane, session/execution lifecycle, sandbox manager, and Console API |
| `brain` | Nanocode turn execution, model calls, and hand leases (when enabled) |
| `codemode-executor` | Code Mode cell execution and connector calls (when enabled) |
| `agent` | Classic sandbox harness and tool shim events, including `tool_call_completed` |
| `iron-proxy` | Credential-injection proxy traffic |
| `token-broker`, `proxy-sync`, `agent-sandbox-controller` | OAuth refreshes, proxy config sync, and sandbox controller events |

Structured JSON stdout fields are parsed under `message_parsed`:

- `slackbotv2`: `event`, `thread_id` (`slack:<channel>:<root_ts>`), `message_id`, `slack_channel`, `slack_message_ts`, `slack_event_type`, `slack_user_id`, `execution_id`.
- `linearbot` / `githubbot`: `event`, `thread_id`, `execution_id`, webhook type/action.
- `api-rs` / `agent`: `event`, `thread_key`, `execution_id`, `tool_name`, `tool_method`, `exit_code`, `duration_ms`.

Note on log levels: dev Logstash drops lines containing uppercase `INFO` on the parsed `k8s-chronosphere` stream unless pods carry the label `collector-log-level: "info"` (and drops `DEBUG` unconditionally). Node/TS services (`slackbotv2`, `linearbot`, `githubbot`) emit lowercase `"level":"info"` and appear in full; Rust services (`api-rs`, `brain`, `codemode-executor`) emit uppercase `"level":"INFO"`, so `WARN`/`ERROR` lines always appear while Rust `INFO` lines require that pod label.

## Queries

Filter on `kubernetes.namespace = "agent-k"` and project only the fields you need. Projecting all of `message_parsed` returns `false`, so project `payload` or specific subfields:

```text
kubernetes.namespace = "agent-k" AND "1796161686.057289" | project _timestamp, service, payload | limit 50
kubernetes.namespace = "agent-k" AND message_parsed.thread_id = "slack:C01234567:1796161457.681909" | project _timestamp, service, message_parsed.event | limit 100
kubernetes.namespace = "agent-k" AND message_parsed.event = "tool_call_completed" | project _timestamp, service, payload | limit 20
kubernetes.namespace = "agent-k" AND service = "slackbotv2" AND message_parsed.slack_channel = "C01234567" | project _timestamp, payload | limit 100
kubernetes.namespace = "agent-k" AND (message_parsed.level = "error" OR message_parsed.level = "ERROR") | project _timestamp, service, payload | limit 50
```

Keep time windows tight (a few minutes around the incident) and always set `limit`. Sample `payload` when discovering field names (`list_log_field_names` is unsupported).

## Tracing a thread or reply

1. Search the message timestamp, issue identifier, or PR number in a tight window around the event to find the ingress (`slackbotv2`, `linearbot`, or `githubbot`) webhook and handoff lines.
2. Pull `thread_id` (or `thread_key`) and `execution_id` from the handoff / session-create lines.
3. Run a `tools.runlayer.batch` call to fetch the thread's lifecycle events and any `error`/`warn` lines across `api-rs`, `brain`, `codemode-executor`, `agent`, and `iron-proxy` in the same window.
4. For Slack replies that landed top-level instead of in-thread, check for `slackbotv2_steering_reaction_failed` (`message_not_found`) or a deleted root message — Slack posts replies to a deleted root as a new top-level message.

Log lines can contain Slack/Linear/GitHub text, user IDs, and tool arguments. Summarize findings in replies and do not paste raw log payloads into shared channels.
