import type { Ctx } from "../centaur";

// Personal Runlayer Plugin MCP connector.
//
// Each invocation resolves the tenant's Runlayer MCP URL from Console's sandbox
// OAuth-app catalog and runs an ephemeral Streamable HTTP MCP session
// (initialize -> notifications/initialized -> operation -> DELETE). The
// connector sends no user identifier or Authorization header: iron-proxy
// injects the active requester's personal owner-only OAuth bearer token on the
// wire for the exact configured MCP URL.

const DEFAULT_CONSOLE_BASE = "http://centaur-console:3000";
const OAUTH_APPS_PATH = "/api/v1/sandbox/oauth_apps";
const APP_SLUG = "runlayer";
const PROTOCOL = "2025-03-26";
const SUPPORTED_PROTOCOLS = new Set(["2025-03-26", "2025-06-18", "2025-11-25"]);
const MAX_LIST_PAGES = 100;

/** An MCP tool definition advertised by Runlayer for the current requester. */
export interface RunlayerTool {
  name: string;
  description?: string;
  inputSchema: Record<string, unknown>;
  [field: string]: unknown;
}

/** One tool invocation in a `batch` call. */
export interface RunlayerBatchCall {
  /** Exact advertised tool name (for example `search_tools` or `execute_tool`). */
  name: string;
  /** JSON object of tool arguments matching the tool's `inputSchema`. */
  arguments?: Record<string, unknown>;
}

/** Outcome of one entry in a `batch` call. */
export interface RunlayerBatchResult {
  name: string;
  result?: unknown;
  error?: string;
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function hasControlOrWhitespace(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    if (code <= 0x20 || code === 0x7f) return true;
  }
  return false;
}

/**
 * Validate a Runlayer MCP resource URL: `https://` with a hostname, optional
 * port 443, no userinfo/query/fragment, and a path ending in `/mcp`.
 */
function validateMcpUrl(raw: unknown): string {
  if (typeof raw !== "string" || !raw || hasControlOrWhitespace(raw)) {
    throw new Error(
      "The Runlayer integration has no valid HTTPS MCP URL; ask an administrator to fix it in Console.",
    );
  }
  const match = /^https:\/\/([^/?#@]+)(\/[^?#]*)$/.exec(raw);
  if (!match) {
    throw new Error(
      "The Runlayer integration has no valid HTTPS MCP URL; ask an administrator to fix it in Console.",
    );
  }
  const authority = match[1];
  const pathname = match[2];
  let host = authority;
  let port = "";
  if (authority.startsWith("[")) {
    const endBracket = authority.indexOf("]");
    if (endBracket < 0) {
      throw new Error(
        "The Runlayer integration has no valid HTTPS MCP URL; ask an administrator to fix it in Console.",
      );
    }
    host = authority.slice(0, endBracket + 1);
    const rest = authority.slice(endBracket + 1);
    if (rest) {
      if (!rest.startsWith(":")) {
        throw new Error(
          "The Runlayer integration has no valid HTTPS MCP URL; ask an administrator to fix it in Console.",
        );
      }
      port = rest.slice(1);
    }
  } else {
    const colon = authority.lastIndexOf(":");
    if (colon >= 0) {
      host = authority.slice(0, colon);
      port = authority.slice(colon + 1);
    }
  }
  if (!host || (port !== "" && port !== "443") || !pathname.endsWith("/mcp")) {
    throw new Error(
      "The Runlayer integration has no valid HTTPS MCP URL; ask an administrator to fix it in Console.",
    );
  }
  return raw;
}

/** Validate an `https://` connect URL with a host and no userinfo. */
function validateConnectUrl(raw: unknown): string | undefined {
  if (typeof raw !== "string" || !raw || hasControlOrWhitespace(raw)) return undefined;
  const match = /^https:\/\/([^/?#@]+)(?:[/?#].*)?$/.exec(raw);
  if (!match || !match[1]) return undefined;
  return raw;
}

function formatError(message: string, connectUrl?: string): Error {
  if (connectUrl) return new Error(`${message} Connect URL: ${connectUrl}`);
  return new Error(message);
}

interface ConnectionInfo {
  url: string;
  connectUrl?: string;
}

async function resolveConnection(ctx: Ctx): Promise<ConnectionInfo> {
  const consoleBase = (ctx.env.CENTAUR_CONSOLE_URL || DEFAULT_CONSOLE_BASE)
    .trim()
    .replace(/\/+$/, "");
  let payload: unknown;
  try {
    const res = await ctx.fetch(`${consoleBase}${OAUTH_APPS_PATH}`, {
      headers: { accept: "application/json" },
    });
    const text = await res.text();
    if (!res.ok) {
      throw new Error(`HTTP ${res.status}`);
    }
    payload = JSON.parse(text);
  } catch {
    throw new Error("Could not load Runlayer configuration from Agent K Console.");
  }
  if (!isPlainObject(payload) || !Array.isArray(payload.data)) {
    throw new Error("Agent K Console returned an invalid OAuth-app catalog.");
  }
  const matches = payload.data.filter(
    (app): app is Record<string, unknown> =>
      isPlainObject(app) && app.slug === APP_SLUG && app.owner_only === true,
  );
  if (matches.length !== 1) {
    throw new Error(
      "Ask an administrator to set up the Runlayer integration in Console Integrations.",
    );
  }
  const url = validateMcpUrl(matches[0].resource);
  const startUrl =
    typeof matches[0].start_url === "string" && matches[0].start_url.trim()
      ? matches[0].start_url.trim()
      : undefined;
  return { url, connectUrl: startUrl };
}

function parseSseReply(text: string, requestId: number): unknown {
  const lines = text.split(/\r?\n/);
  let dataLines: string[] = [];

  const flush = (): unknown | undefined => {
    if (!dataLines.length) return undefined;
    const raw = dataLines.join("\n");
    dataLines = [];
    const parsed: unknown = JSON.parse(raw);
    if (isPlainObject(parsed) && parsed.id === requestId) return parsed;
    return undefined;
  };

  for (const line of lines) {
    if (line.startsWith("data:")) {
      dataLines.push(line.slice(5).trimStart());
    } else if (!line) {
      const matched = flush();
      if (matched !== undefined) return matched;
    }
  }
  const trailing = flush();
  if (trailing !== undefined) return trailing;
  throw new Error("Runlayer returned no supported MCP reply.");
}

class RunlayerSession {
  private readonly ctx: Ctx;
  private readonly url: string;
  private connectUrl?: string;
  private protocol = PROTOCOL;
  private sessionId?: string;
  private nextId = 0;

  constructor(ctx: Ctx, info: ConnectionInfo) {
    this.ctx = ctx;
    this.url = info.url;
    this.connectUrl = info.connectUrl;
  }

  async initialize(timeoutMs?: number): Promise<void> {
    const result = await this.request(
      "initialize",
      {
        protocolVersion: PROTOCOL,
        capabilities: {},
        clientInfo: { name: "centaur-runlayer", version: "0.1.0" },
      },
      timeoutMs,
    );
    if (!isPlainObject(result) || typeof result.protocolVersion !== "string") {
      throw formatError("Runlayer returned an invalid initialize response.", this.connectUrl);
    }
    if (!SUPPORTED_PROTOCOLS.has(result.protocolVersion)) {
      throw formatError(
        "Runlayer selected an unsupported MCP protocol version.",
        this.connectUrl,
      );
    }
    this.protocol = result.protocolVersion;
    await this.send(
      { jsonrpc: "2.0", method: "notifications/initialized" },
      null,
      "POST",
      timeoutMs,
    );
  }

  async listTools(timeoutMs?: number): Promise<RunlayerTool[]> {
    const tools: RunlayerTool[] = [];
    let cursor: string | undefined;
    const seen = new Set<string>();

    for (;;) {
      const params = cursor ? { cursor } : {};
      const result = await this.request("tools/list", params, timeoutMs);
      if (!isPlainObject(result) || !Array.isArray(result.tools)) {
        throw formatError("Runlayer returned an invalid tools/list response.", this.connectUrl);
      }
      for (const tool of result.tools) {
        if (
          !isPlainObject(tool) ||
          typeof tool.name !== "string" ||
          !tool.name ||
          !isPlainObject(tool.inputSchema)
        ) {
          throw formatError("Runlayer returned an invalid tool definition.", this.connectUrl);
        }
        tools.push(tool as RunlayerTool);
      }
      const nextCursor = result.nextCursor;
      if (!nextCursor) return tools;
      if (typeof nextCursor !== "string" || seen.has(nextCursor) || seen.size >= MAX_LIST_PAGES) {
        throw formatError("Runlayer returned an invalid pagination cursor.", this.connectUrl);
      }
      seen.add(nextCursor);
      cursor = nextCursor;
    }
  }

  async callTool(
    name: string,
    args: unknown,
    tools: RunlayerTool[],
    timeoutMs?: number,
  ): Promise<unknown> {
    if (!isPlainObject(args)) {
      throw new Error("Tool arguments must be a JSON object.");
    }
    if (!tools.some((tool) => tool.name === name)) {
      throw new Error("Unknown tool. Use the exact name returned by Runlayer discovery.");
    }
    return this.request("tools/call", { name, arguments: args }, timeoutMs);
  }

  async close(): Promise<void> {
    if (!this.sessionId) return;
    try {
      await this.send(undefined, null, "DELETE");
    } catch {
      // Best-effort session teardown.
    }
  }

  private async request(
    method: string,
    params: Record<string, unknown>,
    timeoutMs?: number,
  ): Promise<unknown> {
    this.nextId += 1;
    const id = this.nextId;
    const reply = await this.send(
      { jsonrpc: "2.0", id, method, params },
      id,
      "POST",
      timeoutMs,
    );
    if (!isPlainObject(reply) || reply.jsonrpc !== "2.0" || reply.id !== id) {
      throw formatError("Runlayer returned an invalid MCP response ID.", this.connectUrl);
    }
    if ("error" in reply) {
      const details = JSON.stringify(reply.error).slice(0, 1000);
      throw formatError(`Runlayer rejected the MCP request: ${details}`, this.connectUrl);
    }
    if (!("result" in reply)) {
      throw formatError("Runlayer omitted the MCP result.", this.connectUrl);
    }
    return reply.result;
  }

  private async send(
    body: Record<string, unknown> | undefined,
    requestId: number | null,
    method: string,
    timeoutMs?: number,
  ): Promise<unknown> {
    const headers: Record<string, string> = {
      accept: "application/json, text/event-stream",
      "mcp-protocol-version": this.protocol,
    };
    if (body !== undefined) headers["content-type"] = "application/json";
    if (this.sessionId) headers["mcp-session-id"] = this.sessionId;

    let res;
    try {
      res = await this.ctx.fetch(this.url, {
        method,
        headers,
        body: body === undefined ? undefined : JSON.stringify(body),
        timeout_ms: timeoutMs,
      });
    } catch (error) {
      // Tools can have side effects: never automatically replay failed calls.
      const detail = error instanceof Error ? error.message : String(error);
      throw new Error(`Runlayer transport failed: ${detail}`);
    }

    const suppliedConnectUrl = validateConnectUrl(res.headers["x-runlayer-connect-url"]);
    if (suppliedConnectUrl) this.connectUrl = suppliedConnectUrl;

    if (res.status === 401) {
      throw formatError(
        "Runlayer authentication is required. Connect or reconnect your account.",
        this.connectUrl,
      );
    }
    if (res.status === 403) {
      throw formatError(
        "Runlayer denied access for this requester (HTTP 403).",
        this.connectUrl,
      );
    }
    if (!res.ok) {
      throw formatError(`Runlayer returned HTTP ${res.status}.`, this.connectUrl);
    }

    const sessionHeader = res.headers["mcp-session-id"];
    if (sessionHeader) this.sessionId = sessionHeader;

    if (requestId === null) return null;

    const media = (res.headers["content-type"] ?? "").split(";", 1)[0].trim().toLowerCase();
    const text = await res.text();
    try {
      if (media === "application/json") {
        return JSON.parse(text);
      }
      if (media === "text/event-stream") {
        return parseSseReply(text, requestId);
      }
    } catch (error) {
      if (error instanceof Error && error.message === "Runlayer returned no supported MCP reply.") {
        throw formatError(error.message, this.connectUrl);
      }
      throw formatError("Runlayer returned malformed MCP data.", this.connectUrl);
    }
    throw formatError("Runlayer returned no supported MCP reply.", this.connectUrl);
  }
}

async function withSession<T>(
  ctx: Ctx,
  timeoutMs: number | undefined,
  fn: (session: RunlayerSession) => Promise<T>,
): Promise<T> {
  const connection = await resolveConnection(ctx);
  const session = new RunlayerSession(ctx, connection);
  try {
    await session.initialize(timeoutMs);
    return await fn(session);
  } finally {
    await session.close();
  }
}

/**
 * List the exact MCP tool names and JSON input schemas available in the active
 * requester's personal Runlayer connection. Call this first when unsure whether
 * tools are advertised directly or via a nested dispatcher (`search_tools` /
 * `execute_tool`).
 */
export async function discover(
  _args: Record<string, never>,
  ctx: Ctx,
): Promise<{ tools: RunlayerTool[] }> {
  const tools = await withSession(ctx, undefined, (session) => session.listTools());
  return { tools };
}

/**
 * Search the active requester's Runlayer tools by capability (for example
 * `"chronosphere query logs range"` or `"linear get document"`). If Runlayer
 * advertises a `search_tools` tool, invokes it and returns its raw MCP result;
 * otherwise filters the discovered tools locally by case-insensitive terms.
 */
export async function search(
  args: { query: string; timeout_ms?: number },
  ctx: Ctx,
): Promise<{ results: unknown }> {
  const results = await withSession(ctx, args.timeout_ms, async (session) => {
    const tools = await session.listTools(args.timeout_ms);
    if (tools.some((tool) => tool.name === "search_tools")) {
      return session.callTool("search_tools", { query: args.query }, tools, args.timeout_ms);
    }
    const terms = args.query.toLowerCase().split(/\s+/).filter(Boolean);
    return tools.filter((tool) => {
      const haystack = `${tool.name} ${tool.description ?? ""}`.toLowerCase();
      return terms.every((term) => haystack.includes(term));
    });
  });
  return { results };
}

/**
 * Call one Runlayer MCP tool as the active requester using its exact advertised
 * `name` and a JSON object of `arguments` (default `{}`). When Runlayer exposes
 * nested tools behind `execute_tool`, pass `name: "execute_tool"` with
 * `arguments: { tool_name: "<discovered_name>", arguments: { ... } }`. Returns
 * Runlayer's raw MCP result (including any connector consent/approval prompts)
 * without retrying on failure.
 */
export async function call(
  args: { name: string; arguments?: Record<string, unknown>; timeout_ms?: number },
  ctx: Ctx,
): Promise<{ result: unknown }> {
  const result = await withSession(ctx, args.timeout_ms, async (session) => {
    const tools = await session.listTools(args.timeout_ms);
    return session.callTool(args.name, args.arguments ?? {}, tools, args.timeout_ms);
  });
  return { result };
}

/**
 * Run several Runlayer tool calls sequentially inside one ephemeral MCP session,
 * reusing the `oauth_apps` lookup, `initialize` handshake, and `tools/list`
 * discovery across all calls. Each entry returns `{ name, result }` or
 * `{ name, error }` so a single failure does not discard earlier results.
 */
export async function batch(
  args: { calls: RunlayerBatchCall[]; timeout_ms?: number },
  ctx: Ctx,
): Promise<{ results: RunlayerBatchResult[] }> {
  if (!Array.isArray(args.calls)) {
    throw new Error("calls must be an array of { name, arguments } objects.");
  }
  const results = await withSession(ctx, args.timeout_ms, async (session) => {
    const tools = await session.listTools(args.timeout_ms);
    const out: RunlayerBatchResult[] = [];
    for (const entry of args.calls) {
      if (!isPlainObject(entry) || typeof entry.name !== "string" || !entry.name) {
        out.push({ name: "", error: "Each call must have a non-empty tool name." });
        continue;
      }
      try {
        const result = await session.callTool(
          entry.name,
          entry.arguments ?? {},
          tools,
          args.timeout_ms,
        );
        out.push({ name: entry.name, result });
      } catch (error) {
        out.push({
          name: entry.name,
          error: error instanceof Error ? error.message : String(error),
        });
      }
    }
    return out;
  });
  return { results };
}
