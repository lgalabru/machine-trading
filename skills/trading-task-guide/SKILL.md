---
name: trading-task-guide
description: Write or review public teaching guides for mtx trading tasks, instruments and strategies, with worked examples, interactive labs, risks and mandate coverage. Use when adding a task guide or reviewing its educational completeness. Not for production strategy selection or ordinary API reference edits.
metadata:
  version: 0.1.2
---

# Teach a trading task

Use the shared [writing-guides skill](../writing-guides/SKILL.md) for teaching
conventions, then apply the task-specific requirements below.
Read `specs/site/guides/README.md` first. It is the source of truth for
guide structure, callouts, glossary integration and lab models. Study
`specs/guides/positions/perp.md` with its `.js` model and
`specs/guides/strategies/selling-a-large-position.md` before drafting.
Reuse those patterns instead of introducing a new renderer or chart library.

## Establish the teaching contract

Identify the reader, the economic position, market mechanism and strategy
decision separately using `specs/concepts.md`. A pool is an interaction endpoint;
a swap and an LP deposit do not produce the same kind of holding. Read the
implementation and normative position, market, venue and mandate specs.
Mark proposals as proposals. A guide must not invent a field, command,
execution capability or guarantee. Link an existing guide when it already
teaches the mechanism; explain what the new task adds.

Keep public examples synthetic. Do not request or publish production wallet
identities, signals, allocations or deployment records. Public benchmark
references may explain their strategy and measured limitations.

## Build the explanation

Use the existing teaching outline: glance and plain-language explanation;
mechanics and where gains come from; costs and losing cases; parameters and
who controls them; risks; when to use and avoid; scenarios; mandate mapping;
check-yourself questions; glossary link.

Carry one small numerical example through the guide. State units and distinguish
token atoms, whole units, quote currency and USD. Show a losing case with the
same assumptions as the winning case. Include fees and explain what the model
omits. For a new instrument, teach the instrument before its strategy.

An interactive lab should answer a concrete question such as how trade size
changes impact or how an exit floor can refuse a sale. Follow the repository's
pure JavaScript model interface. Keep controls bounded, deterministic and
labelled. Check zero, minimum, maximum and failure cases. Never present the
teaching model as the venue's exact execution simulator.

Map each bound to its actual mandate field and unit. Explain missing enforcement
and separate order-specific execution checks from mandate outcome rules.
Show that a loss threshold does not guarantee an executable exit.

## Verify and deliver

Run `npm --prefix specs/site run check` for lab readouts and
`npm --prefix specs/site run build` for publication. Inspect the rendered page
at narrow and wide widths when adding interactive or layout content. Check
the presets' numerical claims against the model output, local links, glossary
terms and neighboring navigation. Test documented mandate examples with the
reference parser and meaningful audit boundaries.

Report guide and implementation status separately. A partial operator checklist
can be useful, but does not complete the task's teaching-guide requirement.
For PumpSwap, extend the bounded-token-entry guide with mechanics, a labelled
impact/exit lab and self-checks before claiming that educational requirement
is complete.
