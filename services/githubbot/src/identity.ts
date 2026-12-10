/**
 * How the bot recognizes itself and the people addressing it.
 *
 * Two names are kept apart on purpose:
 * - the **login** (`userName`) is the GitHub account the bot acts as, matched
 *   against assignees, requested reviewers and comment/commit authors. For a PAT
 *   it's the teammate user; for a GitHub App it's `<slug>[bot]`.
 * - the **mention handle** is what people write after `@` to address the bot.
 *   GitHub can't @-mention an App, so the handle is plain text the bot matches
 *   itself, and can be any name no real account uses.
 */

/** Login comparison: GitHub logins are case-insensitive. */
export function sameLogin(a: string | undefined, b: string | undefined): boolean {
  return !!a && !!b && a.toLowerCase() === b.toLowerCase();
}

/** Whether `labels` contains `label` (case-insensitive, like GitHub's own matching). */
export function hasLabel(labels: readonly string[], label: string | undefined): boolean {
  if (!label) return false;
  const target = label.toLowerCase();
  return labels.some((name) => name.toLowerCase() === target);
}

/**
 * Whether `text` addresses the bot with a standalone `@handle` (case-insensitive).
 *
 * Stricter than the Chat SDK's own check (`@handle\b`), which a short handle
 * would trip on: `@k` must not match `@k-team`, `@kyle`, `foo@k.com`, `org/@k`
 * or `@@k`, or an `@k` quoted in inline code or a fenced code block.
 */
export function mentionsHandle(text: string, handle: string): boolean {
  if (!text || !handle) return false;
  const escaped = handle.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const pattern = new RegExp(`(^|[^a-zA-Z0-9_/@-])@${escaped}(?![a-zA-Z0-9_-])`, "i");
  return pattern.test(stripCode(text));
}

/** Drops fenced code blocks and inline code spans, which quote rather than address. */
function stripCode(text: string): string {
  return text
    .replace(/(^|\n)[ \t]*(`{3,}|~{3,})[^\n]*\n[\s\S]*?(\n[ \t]*\2[ \t]*(?=\n|$)|$)/g, "$1")
    .replace(/(`+)[^`\n]*?\1/g, " ");
}
