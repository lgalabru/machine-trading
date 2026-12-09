// What the site (build.mjs) and the book of guides (epub.mjs) render the
// same way: anchors, escaping, the guides' reading order, their callouts
// and the glossary. One copy, so the book and the pages can't drift apart.

import { Marked } from "marked";

/**
 * The guides' folders in reading order, and the guides `order` names in
 * each: a guide assumes the ones before it (spot builds on the perp guide's
 * example, arbitrage on perps, selling a large position on spot, and the
 * bots trade a perp). Each guide page ends with links to the one before it
 * and the one after; the book's chapters follow the same order.
 */
export const GUIDE_FOLDERS = [
  { dir: "guides/positions", title: "Positions", order: ["perp", "spot", "prediction", "lending"] },
  { dir: "guides/strategies", title: "Strategies", order: ["arbitrage", "propamm-arbitrage", "selling-a-large-position"] },
  { dir: "guides/bots", title: "Bots", order: ["first-strategy", "writing-a-bot", "models", "adding-a-task"] },
  { dir: "guides", title: "Reference" },
];

/** The book of all the guides, built by epub.mjs, at this path in the site. */
export const BOOK = "guides/machine-trading-guides.epub";

/** An anchor for a heading: its text, lowercased, without markup or punctuation. */
export const slug = (text) =>
  text
    .toLowerCase()
    .replace(/<[^>]+>/g, "")
    .replace(/&#?\w+;/g, "")
    .replace(/[^\p{L}\p{N}\s-]/gu, "")
    .trim()
    .replace(/\s+/g, "-");

export const escape = (text) =>
  text.replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c]);

/** Callouts, in guides: a block between `:::kind Optional title` and `:::`. */
export const CALLOUTS = {
  glance: ["◎", "At a glance"],
  eli5: ["✦", "Explain it like I'm five"],
  use: ["✓", "Use it when"],
  avoid: ["✕", "Don't use it when"],
  risk: ["!", "Risk"],
  note: ["i", "Note"],
  example: ["→", "Example"],
  history: ["§", "A bit of history"],
  check: ["?", "Check yourself"],
};

/**
 * The callout extension for marked. `draw(kind, title, body)` renders one
 * callout, given its kind, its title as inline HTML (the kind's own title
 * when it has none) and its body as HTML; a `:::group` wraps the callouts
 * inside it, which open with `::`.
 */
export function calloutExtension(draw) {
  return {
    name: "callout",
    level: "block",
    start: (src) => src.match(/^:::/m)?.index,
    tokenizer(src) {
      const match = /^:::([a-z0-9-]+)[ \t]*([^\n]*)\n([\s\S]*?)\n:::[ \t]*(?:\n+|$)/.exec(src);
      if (!match) return undefined;
      const [raw, kind, title, inner] = match;
      const token = { type: "callout", raw, kind, title: title.trim(), tokens: [] };
      if (kind === "group") token.tokens = this.lexer.blockTokens(inner.replace(/^::/gm, ":::"), []);
      else this.lexer.blockTokens(inner, token.tokens);
      return token;
    },
    renderer(token) {
      const body = this.parser.parse(token.tokens);
      if (token.kind === "group") return draw("group", "", body);
      const known = CALLOUTS[token.kind];
      if (!known) throw new Error(`unknown callout :::${token.kind}`);
      const title = token.title ? new Marked().parseInline(token.title) : known[1];
      return draw(token.kind, title, body);
    },
  };
}

/**
 * The glossary, guides/glossary.md: every `### Term` is an entry, with
 * optional `Also:` (other forms that refer to it) and `Not:` (phrases that
 * contain it but mean something else) lines, which neither the page nor the
 * book shows. The entry's first paragraph is its definition.
 */
export const GLOSSARY = "guides/glossary.md";
export function glossaryOf(markdown) {
  const list = (line) => (line ?? "").split(",").map((s) => s.trim()).filter(Boolean);
  return markdown
    .split(/^### /m)
    .slice(1)
    .map((chunk) => {
      const [heading, ...rest] = chunk.split("\n");
      const term = heading.trim();
      const body = rest.join("\n");
      const also = body.match(/^Also:(.*)$/m)?.[1];
      const not = body.match(/^Not:(.*)$/m)?.[1];
      const text = body.replace(/^(Also|Not):.*$/gm, "").split(/^## /m)[0].trim();
      const first = text.split(/\n\s*\n/)[0].replace(/\n/g, " ");
      const html = new Marked().parseInline(first).replace(/<\/?a\b[^>]*>/g, "");
      return { term, id: slug(term), aliases: list(also), not: list(not), html };
    });
}
export const stripGlossaryData = (markdown) => markdown.replace(/^(Also|Not):.*\n/gm, "");
