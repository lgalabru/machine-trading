// A prediction market's YES probability over time, with the strategy's
// trades on it and the resolution at the end: one chart for a scenario's
// plan and for a recorded replay. Every string from a file goes through
// textContent.

const SVG = "http://www.w3.org/2000/svg";
const W = 640, H = 220, PAD = { left: 40, right: 64, top: 14, bottom: 28 };
const GRID = [0, 0.25, 0.5, 0.75, 1];

/// The chart's model from a scenario plan: a point per step, each a trade.
export function modelFromPlan(plan) {
  return {
    points: plan.steps.map((step, i) => ({
      label: `step ${i + 1}`,
      p: step.yes_price_ppm / 1e6,
      trade: tradeOf(step.action, `${(step.amount_atoms / 1e6).toLocaleString()} USDC in`),
    })),
    resolution: plan.resolution ?? null,
  };
}

/// The chart's model from a replay: a point per recorded frame; a frame
/// that isn't an observation is a trade, sized by what it changed.
export function modelFromReplay(replay) {
  const scale = 10 ** replay.contract.decimals;
  const frames = replay.frames;
  const points = frames.map((frame, i) => {
    const before = frames[i - 1];
    const held = (key) => (before ? (frame[key] - before[key]) / scale : 0);
    const size = frame.action.endsWith("yes") ? held("yes_atoms") : held("no_atoms");
    return {
      label: `slot ${frame.slot}`,
      p: frame.yes_price_ppm === null ? null : frame.yes_price_ppm / 1e6,
      trade: tradeOf(frame.action, `${size >= 0 ? "+" : ""}${size.toLocaleString(undefined, { maximumFractionDigits: 4 })} ${frame.action.endsWith("yes") ? "YES" : "NO"}`),
    };
  });
  return { points, resolution: frames.at(-1)?.phase?.winner ?? null };
}

function tradeOf(action, size) {
  if (action === "observe") return null;
  const [verb, side] = action.split("_");
  return { verb, side, size };
}

const cents = (p) => `${Math.round(p * 100)}¢`;
const pct = (p) => `${Math.round(p * 100)}%`;

/// The chart, as an element, and a way to point at one of its points.
export function probabilityChart(model) {
  const root = el("div", "pm");
  root.append(style());
  const head = el("div", "pm-head", root);
  const big = el("div", "pm-big", head);
  const change = el("div", "pm-change", head);
  const chips = el("div", "pm-chips", head);
  const plot = el("div", "pm-plot", root);
  const tip = el("div", "pm-tip", plot); tip.hidden = true;

  const known = model.points.map((pt, i) => ({ ...pt, i })).filter((pt) => pt.p !== null);
  const slots = model.points.length + (model.resolution ? 1 : 0);
  const x = (i) => PAD.left + (slots <= 1 ? 0 : (i * (W - PAD.left - PAD.right)) / (slots - 1));
  const y = (p) => PAD.top + (1 - p) * (H - PAD.top - PAD.bottom);

  const svg = svgEl("svg", { viewBox: `0 0 ${W} ${H}`, role: "img" });
  svg.setAttribute("aria-label", summary(model, known));
  plot.prepend(svg);
  for (const g of GRID) {
    svg.append(svgEl("line", { x1: PAD.left, x2: W - PAD.right, y1: y(g), y2: y(g), class: g === 0.5 ? "pm-grid mid" : "pm-grid" }));
    const label = svgEl("text", { x: W - PAD.right + 8, y: y(g) + 4, class: "pm-axis" }); label.textContent = pct(g); svg.append(label);
  }
  model.points.forEach((pt, i) => {
    if (model.points.length > 8 && i % Math.ceil(model.points.length / 8)) return;
    const label = svgEl("text", { x: x(i), y: H - 8, class: "pm-axis", "text-anchor": "middle" }); label.textContent = pt.label; svg.append(label);
  });

  // The line steps: a quote holds until the next one.
  const segments = [];
  let d = "";
  for (const [n, pt] of known.entries()) {
    const prev = known[n - 1];
    if (!prev || pt.i !== prev.i + 1) { if (d) segments.push(d); d = `M${x(pt.i)},${y(pt.p)}`; }
    else d += `H${x(pt.i)}V${y(pt.p)}`;
  }
  if (d) segments.push(d);
  for (const path of segments) {
    svg.append(svgEl("path", { d: `${path}V${y(0)}H${x(known[0].i)}Z`, class: "pm-area" }));
    svg.append(svgEl("path", { d: path, class: "pm-line" }));
  }
  const last = known.at(-1);
  if (model.resolution && last) {
    const end = model.resolution === "yes" ? 1 : 0, xe = x(slots - 1);
    svg.append(svgEl("path", { d: `M${x(last.i)},${y(last.p)}H${xe}V${y(end)}`, class: "pm-line resolved" }));
    svg.append(svgEl("circle", { cx: xe, cy: y(end), r: 4.5, class: "pm-end" }));
    const flag = svgEl("text", { x: xe - 10, y: end ? y(end) + 16 : y(end) - 8, class: "pm-flag", "text-anchor": "end" });
    flag.textContent = `Resolved ${model.resolution.toUpperCase()}`; svg.append(flag);
  }
  for (const pt of known.filter((pt) => pt.trade)) {
    const mark = svgEl("g", { class: `pm-trade ${pt.trade.side}`, transform: `translate(${x(pt.i)},${y(pt.p)})` });
    mark.append(svgEl("circle", { r: 7 }));
    const letter = svgEl("text", { y: 3.5, "text-anchor": "middle" }); letter.textContent = pt.trade.side === "yes" ? "Y" : "N";
    mark.append(letter); svg.append(mark);
  }
  const cross = svgEl("line", { y1: PAD.top, y2: H - PAD.bottom, class: "pm-cross" }); cross.style.display = "none";
  const dot = svgEl("circle", { r: 4, class: "pm-dot" }); dot.style.display = "none";
  svg.append(cross, dot);

  function show(i) {
    const pt = model.points[i] ?? last;
    const at = pt?.p ?? last?.p ?? null;
    const first = known[0]?.p ?? null;
    big.replaceChildren();
    if (at === null) { big.textContent = "No quote"; change.textContent = ""; }
    else {
      el("b", "", big).textContent = pct(at);
      el("span", "", big).textContent = " chance";
      const pts = first === null ? 0 : Math.round((at - first) * 100);
      change.className = `pm-change ${pts > 0 ? "up" : pts < 0 ? "down" : ""}`;
      change.textContent = `${pts > 0 ? "▲" : pts < 0 ? "▼" : "•"} ${Math.abs(pts)} pts${pt ? ` · ${pt.label}` : ""}`;
    }
    chips.replaceChildren();
    if (at !== null) {
      chip("Yes", cents(at), "yes");
      chip("No", cents(1 - at), "no");
    }
    if (model.resolution) chip("Resolved", model.resolution.toUpperCase(), `won ${model.resolution}`);
  }
  function chip(name, value, kind) {
    const c = el("span", `pm-chip ${kind}`, chips);
    el("span", "", c).textContent = name;
    el("b", "", c).textContent = value;
  }
  function point(i) {
    const pt = model.points[i];
    if (!pt || pt.p === null) { cross.style.display = dot.style.display = "none"; tip.hidden = true; show(); return; }
    cross.setAttribute("x1", x(i)); cross.setAttribute("x2", x(i)); cross.style.display = "";
    dot.setAttribute("cx", x(i)); dot.setAttribute("cy", y(pt.p)); dot.style.display = "";
    tip.replaceChildren();
    el("b", "", tip).textContent = `${pct(pt.p)} · ${pt.label}`;
    if (pt.trade) el("div", "", tip).textContent = `${pt.trade.verb} ${pt.trade.side.toUpperCase()} · ${pt.trade.size} at ${cents(pt.trade.side === "yes" ? pt.p : 1 - pt.p)}`;
    tip.hidden = false;
    const box = svg.getBoundingClientRect(), scale = box.width / W;
    tip.style.left = `${Math.min(x(i) * scale + 10, box.width - 180)}px`;
    tip.style.top = `${Math.max(y(pt.p) * scale - 46, 0)}px`;
    show(i);
  }
  svg.addEventListener("pointermove", (e) => {
    const box = svg.getBoundingClientRect();
    const at = ((e.clientX - box.left) / box.width) * W;
    let nearest = 0;
    model.points.forEach((_, i) => { if (Math.abs(x(i) - at) < Math.abs(x(nearest) - at)) nearest = i; });
    point(nearest);
  });
  svg.addEventListener("pointerleave", () => point(-1));
  show();
  return { el: root, highlight: point };
}

function summary(model, known) {
  const first = known[0], last = known.at(-1);
  if (!first) return "No YES quotes recorded";
  const trades = model.points.filter((pt) => pt.trade).length;
  return `YES probability from ${pct(first.p)} to ${pct(last.p)} over ${model.points.length} points, ${trades} trades${model.resolution ? `, resolved ${model.resolution.toUpperCase()}` : ""}`;
}

function el(tag, className, parent) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (parent) parent.append(node);
  return node;
}

function svgEl(tag, attrs) {
  const node = document.createElementNS(SVG, tag);
  for (const [k, v] of Object.entries(attrs)) node.setAttribute(k, v);
  return node;
}

function style() {
  const s = document.createElement("style");
  s.textContent = `
  .pm{--pm-accent:var(--accent,#a2ef5b);--pm-no:var(--down,#ff5f57);--pm-line:var(--line,#2a2a2e);--pm-muted:var(--text-3,#8b8b93);font:13px/1.4 system-ui,sans-serif;color:var(--text,inherit)}
  .pm-head{display:grid;grid-template-columns:auto 1fr;align-items:end;gap:2px 14px;margin:0 0 10px}
  .pm-big{font-size:15px;color:var(--pm-muted)} .pm-big b{font-size:32px;line-height:1;font-weight:650;color:var(--text,inherit);font-variant-numeric:tabular-nums}
  .pm-change{grid-column:1;font:12px var(--mono,ui-monospace,monospace);color:var(--pm-muted)} .pm-change.up{color:var(--up,#5ed16a)} .pm-change.down{color:var(--pm-no)}
  .pm-chips{grid-column:2;grid-row:1/span 2;justify-self:end;display:flex;gap:6px;flex-wrap:wrap}
  .pm-chip{display:inline-flex;gap:6px;align-items:center;height:28px;padding:0 10px;border-radius:7px;border:1px solid var(--pm-line);font-size:12px}
  .pm-chip b{font-variant-numeric:tabular-nums} .pm-chip.yes{color:var(--pm-accent);border-color:color-mix(in srgb,var(--pm-accent) 45%,transparent);background:color-mix(in srgb,var(--pm-accent) 9%,transparent)}
  .pm-chip.no{color:var(--pm-no);border-color:color-mix(in srgb,var(--pm-no) 45%,transparent);background:color-mix(in srgb,var(--pm-no) 8%,transparent)}
  .pm-chip.won{color:var(--pm-muted)} .pm-chip.won b{color:var(--text,inherit)}
  .pm-plot{position:relative} .pm-plot svg{display:block;width:100%;height:auto;overflow:visible;touch-action:none}
  .pm-grid{stroke:var(--pm-line);stroke-width:1} .pm-grid.mid{stroke-dasharray:3 4}
  .pm-axis{fill:var(--pm-muted);font:10.5px var(--mono,ui-monospace,monospace)}
  .pm-line{fill:none;stroke:var(--pm-accent);stroke-width:2.2;stroke-linejoin:round} .pm-line.resolved{stroke-dasharray:5 5;opacity:.7}
  .pm-area{fill:var(--pm-accent);opacity:.08;stroke:none}
  .pm-end{fill:var(--text,#fafafa)} .pm-flag{fill:var(--text-2,#bbb);font:600 11px system-ui,sans-serif}
  .pm-trade circle{stroke:#0b0b0c;stroke-width:2} .pm-trade text{font:700 9px system-ui,sans-serif;fill:#071203;pointer-events:none}
  .pm-trade.yes circle{fill:var(--pm-accent)} .pm-trade.no circle{fill:var(--pm-no)} .pm-trade.no text{fill:#fff}
  .pm-cross{stroke:var(--text-3,#888);stroke-width:1;stroke-dasharray:2 3} .pm-dot{fill:var(--text,#fafafa)}
  .pm-tip{position:absolute;z-index:2;min-width:140px;padding:6px 9px;border-radius:7px;border:1px solid var(--pm-line);background:var(--raise,#141416);font-size:12px;pointer-events:none;box-shadow:0 4px 16px rgba(0,0,0,.35)}
  .pm-tip div{color:var(--text-2,#bbb);text-transform:none} .pm-tip div::first-letter{text-transform:uppercase}
  `;
  return s;
}
