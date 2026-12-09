// Prints what every lab shows, for its defaults and for each preset, so a
// guide's claims can be checked against its models without a browser:
//
//   node guides/check.mjs                      every guide
//   node guides/check.mjs ../guides/strategies/arbitrage.md
//
// Read each preset's note next to the readouts printed under it: they must
// agree. Exits non-zero if a model throws or returns a non-finite number.

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { labsOf, modelsFor, readouts } from "./models.mjs";

const here = path.dirname(fileURLToPath(import.meta.url));
const specs = path.resolve(here, "..", "..");

function guides(dir) {
  return fs.readdirSync(dir, { withFileTypes: true }).flatMap((e) => {
    const full = path.join(dir, e.name);
    if (e.isDirectory()) return guides(full);
    return e.name.endsWith(".md") && fs.existsSync(full.replace(/\.md$/, ".js")) ? [full] : [];
  });
}

const files = process.argv.slice(2).map((f) => path.resolve(f));
let failed = false;
for (const file of files.length ? files : guides(path.join(specs, "guides"))) {
  const runtime = modelsFor(file);
  console.log(`\n# ${path.relative(specs, file)}`);
  for (const lab of labsOf(fs.readFileSync(file, "utf8"))) {
    for (const r of readouts(lab, runtime)) {
      console.log(`\n[${lab.model}] ${r.label}${r.note ? `\n  claims: ${r.note}` : ""}`);
      if (r.error && !r.stats.length) {
        failed = true;
        console.log(`  THREW: ${r.error}`);
        continue;
      }
      if (r.error) failed = true;
      for (const s of r.stats) console.log(`  ${s.label}: ${s.text}${s.tone ? ` (${s.tone})` : ""}${s.hint ? ` · ${s.hint}` : ""}`);
      if (r.comment) console.log(`  note: ${r.comment}`);
    }
  }
}
process.exit(failed ? 1 : 0);
