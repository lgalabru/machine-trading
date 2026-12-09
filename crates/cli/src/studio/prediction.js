// Venue-independent rendering of server-validated evidence. All external strings
// use textContent, including contract questions and audit findings.
import { modelFromReplay, probabilityChart } from './prediction-chart.js';

export function mountPrediction(root, { replay, audit }) {
  root.replaceChildren();
  const host = document.createElement('section');
  const shadow = host.attachShadow({ mode: 'open' });
  root.append(host);
  const style = document.createElement('style');
  style.textContent = `
    :host{display:block;font:14px/1.5 system-ui,sans-serif;color:inherit;padding:16px}
    *{box-sizing:border-box} h2{font-size:18px;margin:0 0 8px;overflow-wrap:anywhere}
    p{margin:8px 0;color:inherit} .muted{opacity:.7} .grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(150px,1fr));gap:12px;margin:16px 0}
    .tile{border:1px solid #5556;border-radius:6px;padding:10px} .tile b{display:block;font-size:20px;font-variant-numeric:tabular-nums}
    label{display:block} input{width:100%;accent-color:#a3e635} button{font:inherit;color:inherit;background:transparent;border:1px solid #777;border-radius:4px;padding:5px 10px;cursor:pointer} button:disabled{opacity:.4;cursor:default}
    nav{display:flex;gap:10px;align-items:center} pre{white-space:pre-wrap;overflow-wrap:anywhere;font:12px/1.5 monospace;max-height:220px;overflow:auto}
    summary{cursor:pointer} :focus-visible{outline:2px solid #a3e635;outline-offset:3px}
    .finding{border-left:3px solid #e9b35a;padding-left:12px} .identities{overflow-wrap:anywhere;font-size:12px}
  `;
  shadow.append(style);
  const add = (tag, text, parent = shadow, className = '') => {
    const node = document.createElement(tag); node.textContent = text;
    if (className) node.className = className;
    parent.append(node); return node;
  };
  add('h2', replay.contract.question);
  add('p', replay.synthetic_quotes ? 'Synthetic quotes · recorded evidence' : 'Recorded quotes · provenance supplied by exporter', shadow, 'muted');
  const identities = add('details', '', shadow, 'identities');
  add('summary', 'Contract, issuer and venue', identities);
  for (const [label, value] of [
    ['Contract', replay.contract.id], ['Issuer', replay.contract.issuer],
    ['Venue', replay.listing.venue], ['Market', replay.listing.market],
    ['YES mint', replay.contract.yes_mint], ['NO mint', replay.contract.no_mint],
    ['Collateral mint', replay.contract.collateral_mint],
  ]) add('p', `${label}: ${value}`, identities);
  const chart = probabilityChart(modelFromReplay(replay));
  shadow.append(chart.el);
  const label = add('label', 'Recorded step');
  const slider = document.createElement('input');
  slider.type = 'range'; slider.min = '0'; slider.max = String(replay.frames.length - 1);
  slider.step = '1'; slider.value = '0'; slider.setAttribute('aria-label', 'Recorded prediction step');
  label.append(slider);
  const nav = add('nav', '');
  const back = add('button', 'Previous', nav);
  const next = add('button', 'Next', nav);
  const step = add('span', '', nav); step.setAttribute('aria-live', 'polite');
  const grid = add('div', '', shadow, 'grid');
  const status = add('p', '');
  const finding = add('div', '', shadow, 'finding');
  const verdict = audit.outcome === 'compliant' ? 'Recorded mandate checks passed' :
    audit.outcome === 'violated' ? 'Recorded mandate violation' : 'Mandate evidence incomplete';
  add('strong', verdict, finding);
  add('p', 'Positions and trade sides only. This file is not authenticated and does not authorize live trading.', finding);
  if (audit.finding || audit.reason) add('pre', audit.reason || JSON.stringify(audit.finding, null, 2), finding);
  const policy = add('details', ''); add('summary', 'Inspect mandate', policy);
  add('pre', JSON.stringify(replay.mandate, null, 2), policy);
  const scale = 10 ** replay.contract.decimals;
  const units = n => (n / scale).toLocaleString(undefined, { maximumFractionDigits: replay.contract.decimals });
  function render() {
    const index = Number(slider.value), frame = replay.frames[index];
    grid.replaceChildren();
    const tile = (name, value) => { const node = add('div', name, grid, 'tile'); add('b', value, node); };
    step.textContent = `${index + 1} / ${replay.frames.length} · ${frame.action.replaceAll('_', ' ')} · slot ${frame.slot}`;
    back.disabled = index === 0; next.disabled = index === replay.frames.length - 1;
    tile('Phase', frame.phase.state + (frame.phase.winner ? ` · ${frame.phase.winner.toUpperCase()} wins` : ''));
    tile('YES quote', frame.yes_price_ppm === null ? 'Unavailable' : `${(frame.yes_price_ppm / 10000).toFixed(2)}%`);
    tile('Quote age', frame.quote_slot === null ? 'Unavailable' : `${frame.slot - frame.quote_slot} slots`);
    tile('Cash · collateral units', units(frame.cash_atoms));
    tile('YES held', units(frame.yes_atoms)); tile('NO held', units(frame.no_atoms));
    tile('Issuer collateral', units(frame.collateral_atoms));
    tile('Venue cash', units(frame.venue_cash_atoms)); tile('Treasury', units(frame.treasury_atoms));
    const winner = frame.phase.winner;
    status.textContent = winner
      ? `Redeemable winning tokens: ${units(winner === 'yes' ? frame.yes_atoms : frame.no_atoms)}. Losing tokens pay zero; redemption and venue settlement are separate steps.`
      : 'Unresolved: recorded quotes are not an oracle verdict or a guaranteed fill.';
  }
  slider.addEventListener('input', () => { render(); chart.highlight(Number(slider.value)); });
  back.addEventListener('click', () => { slider.value = String(Number(slider.value) - 1); render(); });
  next.addEventListener('click', () => { slider.value = String(Number(slider.value) + 1); render(); });
  render();
}
