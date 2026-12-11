/**
 * Generic, PII-free structural payload shape summarizer for webhook ingress
 * observability.
 *
 * Replaces every leaf value with its structural type tag (`"string"`,
 * `"empty_string"`, `"number"`, `"boolean"`, `"null"`) and recursively
 * summarizes objects and arrays up to bounded depth/key limits. No emails,
 * user names, IDs, URLs, titles, bodies, or tokens are ever emitted.
 */

export const WEBHOOK_SHAPE_LOG_EVENT = "webhook_payload_shape";

export type ShapeLeaf =
  | "string"
  | "empty_string"
  | "number"
  | "boolean"
  | "null"
  | "undefined"
  | "{...}";

export type ShapeNode =
  | ShapeLeaf
  | []
  | { $array_len: number; $sample: ShapeNode }
  | { [key: string]: ShapeNode | number };

export type WebhookBodyEncoding =
  | "json"
  | "form_json_payload"
  | "form"
  | "empty"
  | "non_json";

export type SummarizeShapeOptions = {
  maxDepth?: number;
  maxKeys?: number;
};

export type WebhookShapeSummary = {
  action?: string;
  body_bytes?: number;
  encoding: WebhookBodyEncoding;
  event_type?: string;
  platform: string;
  route?: string;
  shape: ShapeNode | null;
};

const DEFAULT_MAX_DEPTH = 4;
const DEFAULT_MAX_KEYS = 40;
// Short, strictly identifier-like strings safe to surface as top-level
// event/action discriminators (never free-form text, emails, or URLs).
const SAFE_DISCRIMINATOR = /^[A-Za-z0-9_.:-]{1,64}$/;

function safeDiscriminator(value: unknown): string | undefined {
  if (typeof value !== "string") return undefined;
  const trimmed = value.trim();
  return SAFE_DISCRIMINATOR.test(trimmed) ? trimmed : undefined;
}

/**
 * Recursively reduces an arbitrary JSON-like value to a bounded structural
 * shape tree with all leaf values replaced by type tags.
 */
export function summarizeJsonShape(
  value: unknown,
  options?: SummarizeShapeOptions,
): ShapeNode {
  const maxDepth = options?.maxDepth ?? DEFAULT_MAX_DEPTH;
  const maxKeys = options?.maxKeys ?? DEFAULT_MAX_KEYS;
  return walk(value, 0, maxDepth, maxKeys);
}

function walk(
  value: unknown,
  depth: number,
  maxDepth: number,
  maxKeys: number,
): ShapeNode {
  if (value === null) return "null";
  if (value === undefined) return "undefined";
  const kind = typeof value;
  if (kind === "string") {
    return (value as string).trim().length > 0 ? "string" : "empty_string";
  }
  if (kind === "number") return "number";
  if (kind === "boolean") return "boolean";
  if (Array.isArray(value)) {
    if (value.length === 0) return [];
    if (depth >= maxDepth) {
      return { $array_len: value.length, $sample: "{...}" };
    }
    return {
      $array_len: value.length,
      $sample: walk(value[0], depth + 1, maxDepth, maxKeys),
    };
  }
  if (kind === "object") {
    if (depth >= maxDepth) return "{...}";
    const record = value as Record<string, unknown>;
    const keys = Object.keys(record).sort();
    const out: { [key: string]: ShapeNode | number } = {};
    const limit = Math.min(keys.length, maxKeys);
    for (let i = 0; i < limit; i++) {
      const key = keys[i]!;
      out[key] = walk(record[key], depth + 1, maxDepth, maxKeys);
    }
    if (keys.length > maxKeys) {
      out.$truncated_keys = keys.length - maxKeys;
    }
    return out;
  }
  return "string";
}

function extractDiscriminators(parsed: unknown): {
  action?: string;
  type?: string;
} {
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    return {};
  }
  const obj = parsed as Record<string, unknown>;
  const type = safeDiscriminator(obj.type);
  const action = safeDiscriminator(obj.action);
  return {
    ...(type ? { type } : {}),
    ...(action ? { action } : {}),
  };
}

function parseFormEncoded(rawBody: string): {
  action?: string;
  encoding: "form_json_payload" | "form";
  shape: ShapeNode;
  type?: string;
} | null {
  const params = new URLSearchParams(rawBody);
  const entries = Array.from(params.entries());
  if (entries.length === 0) return null;
  const payload = params.get("payload");
  if (payload) {
    try {
      const parsed: unknown = JSON.parse(payload);
      const disc = extractDiscriminators(parsed);
      return {
        ...disc,
        encoding: "form_json_payload",
        shape: summarizeJsonShape(parsed),
      };
    } catch {
      // Fall through to plain form key summary.
    }
  }
  const keys = Array.from(new Set(entries.map(([key]) => key))).sort();
  const out: { [key: string]: ShapeNode | number } = {};
  const limit = Math.min(keys.length, DEFAULT_MAX_KEYS);
  for (let i = 0; i < limit; i++) {
    const key = keys[i]!;
    const value = params.get(key) ?? "";
    out[key] = value.trim().length > 0 ? "string" : "empty_string";
  }
  if (keys.length > DEFAULT_MAX_KEYS) {
    out.$truncated_keys = keys.length - DEFAULT_MAX_KEYS;
  }
  return { encoding: "form", shape: out };
}

/**
 * Builds a unified, PII-free `webhook_payload_shape` log record from either a
 * raw HTTP webhook body (JSON or form-encoded) or an already-parsed payload
 * object (e.g. Discord Gateway or Express-parsed Teams bodies).
 */
export function buildWebhookShapeLog(input: {
  contentType?: string | null;
  eventType?: string;
  payload?: unknown;
  platform: string;
  rawBody?: string;
  route?: string;
}): WebhookShapeSummary {
  const base: Pick<WebhookShapeSummary, "platform" | "route"> = {
    platform: input.platform,
    ...(input.route ? { route: input.route } : {}),
  };

  if (input.rawBody !== undefined) {
    const bodyBytes = Buffer.byteLength(input.rawBody, "utf8");
    const trimmed = input.rawBody.trim();
    if (!trimmed) {
      return {
        ...base,
        ...(input.eventType ? { event_type: safeDiscriminator(input.eventType) } : {}),
        body_bytes: bodyBytes,
        encoding: "empty",
        shape: null,
      };
    }

    const ct = (input.contentType ?? "").toLowerCase();
    const looksForm =
      ct.includes("application/x-www-form-urlencoded") ||
      /^[A-Za-z0-9_.\-\[\]]+=/.test(trimmed);

    if (!looksForm) {
      try {
        const parsed: unknown = JSON.parse(trimmed);
        const disc = extractDiscriminators(parsed);
        const eventType = safeDiscriminator(input.eventType) ?? disc.type;
        return {
          ...base,
          ...(eventType ? { event_type: eventType } : {}),
          ...(disc.action ? { action: disc.action } : {}),
          body_bytes: bodyBytes,
          encoding: "json",
          shape: summarizeJsonShape(parsed),
        };
      } catch {
        // Not valid JSON and not form-encoded.
      }
    } else {
      const form = parseFormEncoded(trimmed);
      if (form) {
        const eventType = safeDiscriminator(input.eventType) ?? form.type;
        return {
          ...base,
          ...(eventType ? { event_type: eventType } : {}),
          ...(form.action ? { action: form.action } : {}),
          body_bytes: bodyBytes,
          encoding: form.encoding,
          shape: form.shape,
        };
      }
    }

    return {
      ...base,
      ...(input.eventType ? { event_type: safeDiscriminator(input.eventType) } : {}),
      body_bytes: bodyBytes,
      encoding: "non_json",
      shape: null,
    };
  }

  const disc = extractDiscriminators(input.payload);
  const eventType = safeDiscriminator(input.eventType) ?? disc.type;
  return {
    ...base,
    ...(eventType ? { event_type: eventType } : {}),
    ...(disc.action ? { action: disc.action } : {}),
    encoding: input.payload === undefined ? "empty" : "json",
    shape:
      input.payload === undefined ? null : summarizeJsonShape(input.payload),
  };
}
