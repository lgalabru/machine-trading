// Renders the guides as one EPUB 3 book, guides/machine-trading-guides.epub
// in the site, for reading offline and for onboarding someone to trading.
//
// The book keeps the guides' learning method. Every "Check yourself" answer
// is a footnote, opened after writing your own (readers that support EPUB
// footnotes show it as a pop-up). A lab can't run in a book: its starting
// values and presets become an exercise, each preset's result a footnote
// computed from the lab's own model, with a link to the interactive figure.
// The first mention of a glossary term in each section links to its entry.
//
//   node epub.mjs            after build.mjs, which empties _site

import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import zlib from "node:zlib";
import { Marked } from "marked";
import { modelsFor, readouts } from "./guides/models.mjs";
import { BOOK, CALLOUTS, GLOSSARY, GUIDE_FOLDERS, calloutExtension, escape, glossaryOf, slug, stripGlossaryData } from "./shared.mjs";

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, "..");
const SITE = "https://lgalabru.github.io/machine-trading";
const REPOSITORY = "https://github.com/lgalabru/machine-trading/blob/main";
const TITLE = "Machine Trading: the guides";
const LEARNING = "guides/learning.md";
// A guide is a few hundred lines; past this the build stops rather than
// pack something nobody wrote.
const CHAPTER_BYTES_MAX = 512 * 1024;
const CHAPTERS_MAX = 64;

const rel = (file) => path.relative(root, file).split(path.sep).join("/");

/** The guides in the book's order: the method, the reading path, the glossary. */
function guides() {
  const all = fs.readdirSync(path.join(root, "guides"), { recursive: true }).map((f) => `guides/${f.split(path.sep).join("/")}`);
  const inFolder = (dir) => all.filter((f) => f.endsWith(".md") && path.posix.dirname(f) === dir).sort();
  const ordered = GUIDE_FOLDERS.filter((folder) => folder.order).flatMap(({ dir, order }) => {
    const files = inFolder(dir);
    const named = order.map((name) => {
      const file = `${dir}/${name}.md`;
      if (!files.includes(file)) throw new Error(`${dir}: its reading order names ${name}, and there is no ${name}.md`);
      return file;
    });
    return [...named, ...files.filter((f) => !named.includes(f))];
  });
  const reference = inFolder("guides").filter((f) => f !== LEARNING && f !== GLOSSARY);
  const book = [LEARNING, ...ordered, ...reference, GLOSSARY];
  if (book.length > CHAPTERS_MAX) throw new Error(`${book.length} chapters, ${CHAPTERS_MAX} at most`);
  return book.map((page, i) => ({ page, file: path.join(root, page), xhtml: `chapter-${String(i + 1).padStart(2, "0")}.xhtml` }));
}

const chapters = guides();
const glossaryMarkdown = fs.readFileSync(path.join(root, GLOSSARY), "utf8");
const terms = glossaryOf(glossaryMarkdown);
const chapterOf = new Map(chapters.map((c) => [c.page, c]));
const glossaryXhtml = chapterOf.get(GLOSSARY).xhtml;

/**
 * A link written in a guide, for the book: a guide to its chapter, any other
 * spec to its page on the site, a file outside specs/ to the repository.
 */
function rewrite(href, page) {
  if (/^([a-z]+:|#)/i.test(href)) return href;
  const [target, anchor] = href.split("#");
  const resolved = path.posix.normalize(path.posix.join(path.posix.dirname(page), target));
  const hash = anchor ? `#${anchor}` : "";
  if (resolved.startsWith("../")) return `${REPOSITORY}/${resolved.slice(3)}${hash}`;
  const chapter = chapterOf.get(resolved);
  if (chapter) return `${chapter.xhtml}${hash}`;
  if (target.endsWith("/")) return `${SITE}/${resolved === "guides" ? "guides/index.html" : "index.html"}`;
  return `${SITE}/${resolved === "README.md" ? "index.html" : resolved.replace(/\.md$/, ".html")}${hash}`;
}

/** Every form of every term, longest first, so "maintenance margin" wins over "margin". */
const forms = new Map();
for (const t of terms) for (const f of [t.term, ...t.aliases]) forms.set(f.toLowerCase(), t);
const alternatives = [...forms.keys()].sort((a, b) => b.length - a.length).map((f) => escape(f).replace(/[.*+?^${}()|[\]\\]/g, "\\$&"));
const TERM = new RegExp(`(?<![\\w-])(${alternatives.join("|")})(?![\\w-])`, "gi");

/** Whether the match at [start, end) of `text` is inside a phrase the term excludes. */
function excluded(term, text, start, end) {
  const lower = text.toLowerCase();
  for (const phrase of term.not) {
    const p = escape(phrase.toLowerCase());
    for (let i = lower.indexOf(p); i !== -1; i = lower.indexOf(p, i + 1)) if (i <= start && i + p.length >= end) return true;
  }
  return false;
}

/** One chapter: its XHTML body, its title and its headings, for the table of contents. */
function chapter({ page, file }, index) {
  const raw = fs.readFileSync(file, "utf8");
  if (raw.length > CHAPTER_BYTES_MAX) throw new Error(`${page}: past ${CHAPTER_BYTES_MAX} bytes`);
  const markdown = page === GLOSSARY ? stripGlossaryData(raw) : raw;
  const bare = (markdown.match(/^#\s+(.+)$/m)?.[1] ?? page).replace(/`/g, "").replace(/^Guide:\s*/, "").trim();
  const title = bare.charAt(0).toUpperCase() + bare.slice(1);
  // "guide" is every chapter's status: only what follows it says anything.
  const status = markdown.match(/^Status:\s*(.+)$/m)?.[1]?.trim().replace(/^guide;?\s*/i, "") || null;
  const state = { notes: [], seen: new Set(), quiet: 0, section: null, ids: new Map(), headings: [] };
  const note = (html) => {
    const id = `note-${index + 1}-${state.notes.length + 1}`;
    state.notes.push({ id, html });
    return id;
  };
  // Inside a heading, a link or a callout's title nothing is linked to the glossary.
  const quietly = (render) => { state.quiet += 1; try { return render(); } finally { state.quiet -= 1; } };
  const marked = new Marked({
    gfm: true,
    extensions: [calloutExtension((kind, heading, body) => drawCallout(kind, quietly(() => heading), body, note))],
    renderer: {
      code({ text, lang }) {
        if (lang === "lab") return drawLab(JSON.parse(text), file, page, note);
        return false;
      },
      heading({ tokens, depth }) {
        const html = quietly(() => this.parser.parseInline(tokens));
        if (depth === 1) return "";
        const base = slug(html) || "section";
        const seen = state.ids.get(base) ?? 0;
        state.ids.set(base, seen + 1);
        const id = seen ? `${base}-${seen + 1}` : base;
        // Each section links each term again, once.
        if (depth === 2) state.seen = new Set();
        if (page === GLOSSARY && depth === 3) state.section = id;
        if (depth <= 3) state.headings.push({ depth, id, html });
        return `<h${depth} id="${id}">${html}</h${depth}>\n`;
      },
      link({ href, title, tokens }) {
        const text = quietly(() => this.parser.parseInline(tokens));
        return `<a href="${escape(rewrite(href, page))}"${title ? ` title="${escape(title)}"` : ""}>${text}</a>`;
      },
      text(token) {
        if (token.tokens) return this.parser.parseInline(token.tokens);
        const html = token.escaped ? token.text : escape(token.text);
        return state.quiet ? html : linkTerms(html, state, page);
      },
    },
  });
  const body = xhtml(marked.parse(markdown.replace(/^#\s+.*$/m, "").replace(/^Status:.*$/m, "")));
  const notes = state.notes.length
    ? `<section class="notes" epub:type="footnotes"><h2 id="notes-${index + 1}">Answers and results</h2><p class="lede">Open each only after writing your own answer or prediction.</p>${state.notes
        .map((n) => `<aside epub:type="footnote" id="${n.id}" class="note">${xhtml(n.html)}<p class="back"><a href="#ref-${n.id}">Back to the question</a></p></aside>`)
        .join("\n")}</section>`
    : "";
  return { title, status, headings: state.headings, html: `<h1>${escape(title)}</h1>${status ? `<p class="status">${escape(status)}</p>` : ""}\n${body}\n${notes}` };
}

/** Link the first mention of each term in this section, never inside its own entry. */
function linkTerms(html, state, page) {
  return html.replace(TERM, (match, _form, offset, whole) => {
    const term = forms.get(match.toLowerCase()) ?? forms.get(match.toLowerCase().replace(/&#39;/g, "'"));
    if (!term || state.seen.has(term.id) || term.id === state.section || excluded(term, whole, offset, offset + match.length)) return match;
    state.seen.add(term.id);
    const href = page === GLOSSARY ? `#${term.id}` : `${glossaryXhtml}#${term.id}`;
    return `<a class="term" href="${href}">${match}</a>`;
  });
}

/** A callout: a check is its question, with its answer in a footnote; the rest an aside. */
function drawCallout(kind, title, body, note) {
  if (kind === "group") return `<div class="callouts">${body}</div>\n`;
  if (kind === "check") {
    const id = note(`<p class="note-title">${title}</p>${body}`);
    return `<aside class="callout callout-check"><p class="callout-title"><span class="icon">?</span>${title}</p><p class="reveal">Write your answer, then <a epub:type="noteref" id="ref-${id}" href="#${id}">open the reasoning</a>.</p></aside>\n`;
  }
  const [icon] = CALLOUTS[kind];
  return `<aside class="callout callout-${kind}"><p class="callout-title"><span class="icon">${icon}</span>${title}</p>${body}</aside>\n`;
}

/** A lab as an exercise: its starting values, and each preset to predict before its result. */
function drawLab(lab, file, page, note) {
  const inline = (text) => (text ? new Marked().parseInline(text) : "");
  const runtime = modelsFor(file);
  if (!runtime.models[lab.model]) throw new Error(`${page}: lab ${lab.model}: no model registers it`);
  const results = readouts(lab, runtime);
  const broken = results.find((r) => r.error);
  if (broken) throw new Error(`${page}: lab ${lab.model}, ${broken.label}: ${broken.error}`);
  const value = (c) => (c.type === "choice" ? (c.options.find(([v]) => v === c.value)?.[1] ?? c.value) : c.value);
  const controls = lab.controls.map((c) => `<tr><td>${inline(c.label)}</td><td>${escape(String(value(c)))}</td></tr>`).join("");
  const readout = (r) => `<table class="readout"><tbody>${r.stats.map((s) => `<tr><td>${inline(s.label)}</td><td>${escape(s.text)}</td></tr>`).join("")}</tbody></table>${r.comment ? `<p>${inline(r.comment)}</p>` : ""}`;
  const cases = results.map((r) => {
    const name = r.label === "defaults" ? "The starting values above" : inline(r.label);
    const set = r.label === "defaults" ? "" : Object.entries(lab.presets.find((p) => p.label === r.label).set).map(([id, v]) => `${lab.controls.find((c) => c.id === id)?.label ?? id}: ${v}`).join(", ");
    const id = note(`<p class="note-title">${inline(lab.title ?? lab.model)}: ${name.charAt(0).toLowerCase() + name.slice(1)}</p>${r.note ? `<p>${inline(r.note)}</p>` : ""}${readout(r)}`);
    return `<li><strong>${name}</strong>${set ? ` (${escape(set)})` : ""}: predict, then <a epub:type="noteref" id="ref-${id}" href="#${id}">check the result</a>.</li>`;
  });
  const online = `${SITE}/${page.replace(/\.md$/, ".html")}`;
  return `<figure class="lab">
<p class="lab-title">Lab: ${inline(lab.title ?? lab.model)}</p>${lab.lede ? `<p>${inline(lab.lede)}</p>` : ""}
<table class="controls"><thead><tr><th>Control</th><th>Starting value</th></tr></thead><tbody>${controls}</tbody></table>
<ol class="cases">${cases.join("")}</ol>
<p class="online">The figure is interactive <a href="${online}">in the online guide</a>: move one control at a time and explain what changed.</p>
${lab.caption ? `<figcaption>${new Marked().parse(lab.caption)}</figcaption>` : ""}
</figure>
`;
}

/** HTML as XHTML: void elements closed, no entity XML doesn't define, no HTML4 attribute. */
function xhtml(html) {
  return html
    .replace(/<(br|hr|img|input|col|wbr)\b([^>]*?)\s*\/?>/g, "<$1$2/>")
    .replace(/&nbsp;/g, "&#160;")
    .replace(/ (checked|disabled)=""/g, ' $1="$1"')
    // A table column's alignment: EPUB 3 has no `align` attribute.
    .replace(/ align="(left|right|center)"/g, ' style="text-align: $1"');
}

const page = (title, body, extra = "") => `<?xml version="1.0" encoding="utf-8"?>
<!DOCTYPE html>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops" xml:lang="en" lang="en">
<head><meta charset="utf-8"/><title>${escape(title)}</title><link rel="stylesheet" type="text/css" href="style.css"/>${extra}</head>
<body>
${body}
</body>
</html>
`;

const HOW_TO_READ = `<h1>How to read this book</h1>
<p>These guides teach trading the way a good tutor would: by asking before telling. Each one opens with three questions. Answer them, in writing, before you read on; "I don't know" is a fine answer, and it tells you where to start.</p>
<p>Every "Check yourself" question hides its reasoning in a note. Write your answer first, then open the note. If you needed it, mark the attempt as assisted and try again later with different numbers. Reading an answer is not evidence that you can solve the problem.</p>
<p>The online guides have interactive labs. Here each lab is an exercise: its starting values, and a few cases to predict. Predict each before opening its result, which is computed from the same model the online figure draws.</p>
<p>Words defined in the glossary are linked the first time they appear in a section. Try to explain a word in your own words before following the link.</p>
<p>Read the chapters in order if you are new to trading: the instruments first, then the strategies, then the bots that trade them. Every figure is a teaching example with made-up prices: a working exercise does not show that a strategy works in a live market.</p>
<p>The guides are not normative: where a guide and a specification disagree, <a href="${SITE}/index.html">the specification</a> is right. This book is built from the guides in <a href="https://github.com/lgalabru/machine-trading/tree/main/specs/guides">the repository</a>, each time they change.</p>`;

const COVER = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 600 900" width="100%" height="100%" preserveAspectRatio="xMidYMid meet" role="img" aria-label="${escape(TITLE)}">
<rect width="600" height="900" fill="#0a0a0c"/>
${Array.from({ length: 22 }, (_, i) => { const h = 40 + ((i * 37) % 190); return `<rect x="${40 + i * 24}" y="${560 - h}" width="10" height="${h}" rx="5" fill="${i < 9 ? "#ff5f57" : "#9bdc28"}" opacity="${(0.18 + (i % 5) * 0.06).toFixed(2)}"/>`; }).join("")}
<text x="300" y="380" text-anchor="middle" font-family="Helvetica, Arial, sans-serif" font-size="96" font-weight="700" font-style="italic" fill="#b6f22e">MTX</text>
<text x="300" y="660" text-anchor="middle" font-family="Helvetica, Arial, sans-serif" font-size="40" font-weight="600" fill="#fafafa">Machine Trading</text>
<text x="300" y="712" text-anchor="middle" font-family="Helvetica, Arial, sans-serif" font-size="28" fill="#a1a1aa">the guides</text>
<text x="300" y="820" text-anchor="middle" font-family="Helvetica, Arial, sans-serif" font-size="18" fill="#71717a">Positions, strategies and bots, one question at a time</text>
</svg>`;

const STYLE = `body { font-family: Georgia, "Iowan Old Style", serif; line-height: 1.5; margin: 0 1em; }
h1, h2, h3, h4, .callout-title, .lab-title, th { font-family: Helvetica, Arial, sans-serif; line-height: 1.25; }
h1 { font-size: 1.6em; margin-top: 1.2em; }
h2 { font-size: 1.25em; margin-top: 1.6em; }
h3 { font-size: 1.05em; }
.status { color: #666; font-size: 0.85em; font-style: italic; }
code, pre { font-family: Menlo, Consolas, monospace; font-size: 0.85em; }
pre { white-space: pre-wrap; border-left: 3px solid #9bdc28; padding-left: 0.8em; }
table { border-collapse: collapse; margin: 0.8em 0; font-size: 0.9em; }
th, td { border-bottom: 1px solid #ccc; padding: 0.25em 0.6em; text-align: left; vertical-align: top; }
.callout { border-left: 3px solid #9bdc28; padding: 0.2em 0.9em; margin: 1em 0; background: rgba(155, 220, 40, 0.06); }
.callout-risk, .callout-avoid { border-left-color: #e5484d; }
.callout-check { border-left-color: #f5b74a; }
.callout-title { font-weight: 600; margin: 0.4em 0; }
.icon { margin-right: 0.4em; }
.lab { border: 1px solid #ccc; padding: 0.4em 0.9em; margin: 1.2em 0; }
.lab-title { font-weight: 700; }
.cases li { margin: 0.3em 0; }
.online, figcaption { font-size: 0.85em; color: #555; }
a.term { color: inherit; text-decoration: underline dotted; }
.notes { margin-top: 3em; border-top: 1px solid #ccc; }
.note { margin: 1em 0; font-size: 0.92em; }
.note-title { font-weight: 600; }
.lede { font-style: italic; }
.back { font-size: 0.85em; }
.cover { margin: 0; padding: 0; text-align: center; }
`;

/** The package's files, by path inside the book. */
function book() {
  const rendered = chapters.map((c, i) => ({ ...c, ...chapter(c, i) }));
  const files = new Map();
  files.set("OEBPS/style.css", STYLE);
  files.set("OEBPS/cover.xhtml", page(TITLE, `<div class="cover">${COVER}</div>`).replace("<body>", '<body class="cover">'));
  files.set("OEBPS/how-to-read.xhtml", page("How to read this book", HOW_TO_READ));
  for (const c of rendered) files.set(`OEBPS/${c.xhtml}`, page(c.title, c.html));
  const toc = rendered
    .map((c) => {
      const sections = c.headings.filter((h) => h.depth === 2).map((h) => `<li><a href="${c.xhtml}#${h.id}">${h.html.replace(/<[^>]+>/g, "")}</a></li>`).join("");
      return `<li><a href="${c.xhtml}">${escape(c.title)}</a>${sections ? `<ol>${sections}</ol>` : ""}</li>`;
    })
    .join("\n");
  files.set("OEBPS/nav.xhtml", page("Contents", `<nav epub:type="toc" id="toc"><h1>Contents</h1><ol><li><a href="how-to-read.xhtml">How to read this book</a></li>\n${toc}</ol></nav>
<nav epub:type="landmarks" hidden="hidden"><ol><li><a epub:type="cover" href="cover.xhtml">Cover</a></li><li><a epub:type="bodymatter" href="how-to-read.xhtml">Start</a></li><li><a epub:type="glossary" href="${glossaryXhtml}">Glossary</a></li></ol></nav>`));
  const spine = ["cover.xhtml", "how-to-read.xhtml", ...rendered.map((c) => c.xhtml)];
  // The identifier and date come from the content, so an unchanged book
  // builds to the same bytes.
  const digest = crypto.createHash("sha256").update([...files.values()].join("\0")).digest("hex");
  const uuid = `${digest.slice(0, 8)}-${digest.slice(8, 12)}-5${digest.slice(13, 16)}-a${digest.slice(17, 20)}-${digest.slice(20, 32)}`;
  const modified = process.env.SOURCE_DATE_EPOCH ? new Date(Number(process.env.SOURCE_DATE_EPOCH) * 1000) : new Date();
  const items = [
    `<item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>`,
    `<item id="style" href="style.css" media-type="text/css"/>`,
    `<item id="cover" href="cover.xhtml" media-type="application/xhtml+xml" properties="svg"/>`,
    ...spine.slice(1).map((f) => `<item id="${f.replace(/\.xhtml$/, "")}" href="${f}" media-type="application/xhtml+xml"/>`),
  ].join("\n    ");
  files.set("OEBPS/content.opf", `<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="book-id" xml:lang="en">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:identifier id="book-id">urn:uuid:${uuid}</dc:identifier>
    <dc:title>${escape(TITLE)}</dc:title>
    <dc:creator>Machine Trading contributors</dc:creator>
    <dc:language>en</dc:language>
    <dc:publisher>Machine Trading</dc:publisher>
    <dc:rights>See the repository's license</dc:rights>
    <dc:source>https://github.com/lgalabru/machine-trading</dc:source>
    <meta property="dcterms:modified">${modified.toISOString().replace(/\.\d{3}Z$/, "Z")}</meta>
  </metadata>
  <manifest>
    ${items}
  </manifest>
  <spine>
    ${spine.map((f) => `<itemref idref="${f.replace(/\.xhtml$/, "")}"/>`).join("\n    ")}
  </spine>
</package>
`);
  return files;
}

// A zip written by hand: EPUB needs `mimetype` first and uncompressed, and
// the standard library deflates; a dependency for the rest isn't worth it.
const CRC_TABLE = Array.from({ length: 256 }, (_, n) => {
  let c = n;
  for (let k = 0; k < 8; k += 1) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
  return c >>> 0;
});
function crc32(bytes) {
  let c = 0xffffffff;
  for (const b of bytes) c = CRC_TABLE[(c ^ b) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}
// 1980-01-01, the zip format's epoch: fixed, so the bytes don't change with the clock.
const DOS_TIME = 0, DOS_DATE = (0 << 9) | (1 << 5) | 1;
function zip(entries) {
  const locals = [], centrals = [];
  let offset = 0;
  for (const [name, content] of entries) {
    const data = Buffer.from(content);
    const stored = name === "mimetype";
    const body = stored ? data : zlib.deflateRawSync(data, { level: 9 });
    const fileName = Buffer.from(name);
    const crc = crc32(data);
    const header = (signature, extra) => {
      const b = Buffer.alloc(signature === 0x04034b50 ? 30 : 46);
      let at = 0;
      const u32 = (v) => { b.writeUInt32LE(v >>> 0, at); at += 4; };
      const u16 = (v) => { b.writeUInt16LE(v, at); at += 2; };
      u32(signature);
      if (signature === 0x02014b50) u16(20);
      u16(20); u16(0x0800); u16(stored ? 0 : 8); u16(DOS_TIME); u16(DOS_DATE);
      u32(crc); u32(body.length); u32(data.length); u16(fileName.length); u16(0);
      if (signature === 0x02014b50) { u16(0); u16(0); u16(0); u32(0); u32(extra); }
      return b;
    };
    locals.push(header(0x04034b50), fileName, body);
    centrals.push(header(0x02014b50, offset), fileName);
    offset += 30 + fileName.length + body.length;
  }
  const central = Buffer.concat(centrals);
  const end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50, 0);
  end.writeUInt16LE(entries.length, 8);
  end.writeUInt16LE(entries.length, 10);
  end.writeUInt32LE(central.length, 12);
  end.writeUInt32LE(offset, 16);
  return Buffer.concat([...locals, central, end]);
}

const files = book();
const container = `<?xml version="1.0" encoding="utf-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>
`;
const entries = [["mimetype", "application/epub+zip"], ["META-INF/container.xml", container], ...[...files].sort(([a], [b]) => a.localeCompare(b))];
const target = path.join(here, "_site", BOOK);
fs.mkdirSync(path.dirname(target), { recursive: true });
fs.writeFileSync(target, zip(entries));
if (process.env.EPUB_UNPACKED) {
  // For checking: the same files, unzipped, under the given directory.
  for (const [name, content] of entries) {
    const file = path.join(process.env.EPUB_UNPACKED, name);
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, content);
  }
}
console.log(`built ${path.relative(process.cwd(), target)}: ${chapters.length} chapters, ${fs.statSync(target).size} bytes`);
