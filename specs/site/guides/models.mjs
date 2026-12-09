// The labs' models without a page: mt.js and each guide's script, run in
// Node, so a lab's readouts can be printed (check.mjs) or written into the
// book of guides (epub.mjs) for its starting values and each preset.

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));

/** Load mt.js once; returns its `MT` and a registry the guides' scripts fill. */
function runtime() {
  globalThis.window = {};
  globalThis.document = { addEventListener() {} };
  new Function(fs.readFileSync(path.join(here, "mt.js"), "utf8"))();
  const MT = window.MT;
  const models = {};
  globalThis.MT = { ...MT, register: (name, fn) => (models[name] = fn) };
  return { MT, models };
}
let loaded = null;

/** The models a guide's script registers, and the runtime's formatter. */
export function modelsFor(guide) {
  loaded ??= runtime();
  const script = guide.replace(/\.md$/, ".js");
  if (fs.existsSync(script)) new Function(fs.readFileSync(script, "utf8"))();
  return loaded;
}

/** The guide's labs: the JSON of every ```lab block, in order. */
export const labsOf = (markdown) => [...markdown.matchAll(/```lab\n([\s\S]*?)```/g)].map(([, json]) => JSON.parse(json));

/**
 * A lab's readouts for its defaults and each preset: `{ label, note, stats:
 * [{ label, text, tone, hint }], comment, error }`. A model that throws or
 * returns a non-finite number is reported, not hidden.
 */
export function readouts(lab, { MT, models }) {
  const defaults = Object.fromEntries(lab.controls.map((c) => [c.id, c.value]));
  return [{ label: "defaults", set: {} }, ...(lab.presets ?? [])].map((preset) => {
    try {
      const out = models[lab.model]({ ...defaults, ...(lab.fixed ?? {}), ...preset.set });
      const stats = (out.stats ?? []).map((s) => ({
        label: s.label,
        text: typeof s.value === "number" ? MT.format(s.format, s.value) : String(s.value),
        tone: s.tone,
        hint: s.hint,
      }));
      const error = stats.some((s) => /NaN|Infinity/.test(s.text)) ? "a readout isn't a finite number" : null;
      return { label: preset.label, note: preset.note, stats, comment: out.note, error };
    } catch (error) {
      return { label: preset.label, note: preset.note, stats: [], comment: null, error: error.message };
    }
  });
}
