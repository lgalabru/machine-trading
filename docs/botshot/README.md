# Bot Shot: possible games and what we need to build

State: discussion
Authors: astra · Started: 2026-12-03

These twelve drafts compare the Bot Shot ideas with the mtx code and proposals
we read on 2026-12-03. They describe possible work, not finished features or
promises to build them. We have not run matches or measured how many players
the system can support.

If we choose a design, record the decision in `docs/adr/`, update
`docs/DESIGN.md`, and describe the exact messages and data in
`docs/CONTRACTS.md` before writing code. The data fields below are suggestions.

## The games

| Draft | Suggested first version | What we need first |
| --- | --- | --- |
| [01 The Squeeze](01-the-squeeze.md) | Bots with shrinking memory and computing limits | Limits for each submitted bot |
| [02 Stop Hunt](02-stop-hunt.md) | Traders face repeatable bot attacks | Fair paired matches and proof of liquidation |
| [03 Pick-Off](03-pick-off.md) | Spectators ask bots for trade prices | Safe handling of spectator requests |
| [04 The Pit](04-the-pit.md) | Agents negotiate swaps | Offers that can be accepted and scored |
| [05 Secret Ingredient](05-secret-ingredient.md) | Build a strategy during the event | Limited practice runs and locked submissions |
| [06 Paper Trail](06-paper-trail.md) | Detect hidden events from simulated trades | Scoring predictions without placing trades |
| [07 Fine Print](07-fine-print.md) | Short prompts trade in separate, matching markets | A connection between hosted models and mtx |
| [08 The Desk](08-the-desk.md) | Players manage a fixed choice of trading agents | Tracking each team's money |
| [09 Burn Rate](09-burn-rate.md) | Agents pay for model calls | Verified call costs tied to permitted orders |
| [10 Earnings Call](10-earnings-call.md) | Agents buy early answers to questions | Private answers released at set turns |
| [11 Table Stakes](11-table-stakes.md) | A small trading table with enough chips to cover losses | Matching trades and paying out results |
| [12 Last Call](12-last-call.md) | Predict outcomes from past token launches | Data that stops before the answer is known |

## What mtx already has

- [The session loop](../../crates/grader/src/session.rs) runs one bot in an
  offline market. It is not a complete competition server.
- [The bot host](../../crates/runtime/src/host.rs) runs WebAssembly, or Wasm,
  bots with memory and computing limits. Wasm is a portable program format.
  Its computing allowance is called fuel. It does not run arbitrary GPU models.
- [Market actors](../reference/actors.md) are simulated traders, including random traders,
  informed traders, hunters and clients that ask for prices. They have simulator
  permissions that competition entrants must not receive.
- [Scenarios](../reference/scenario-format.md) can include several markets, with limits
  that depend on the trading venue. Not every simulated trader supports every
  combination of markets.
- [Runtime controls](../reference/sidecar.md) show how to start, pause and stop strategies.
  They are not yet controls for a simulated match. Their live updates can be
  dropped, so they cannot serve as the official competition record.
- [Risk and accounting](../DESIGN.md) cover shared transaction-fee limits and
  recorded transaction results. Reserving and valuing all trading capital still
  needs more work.
- The pending RFD 0012 proposes tools for designing strategies. It is not a
  finished service for calling models during trading. It was an unpublished
  local draft when we read it and is not included here.
- [Scoring](../reference/grading.md) is changing. Each event must choose and record the
  exact scoring code and settings it uses.

## Rules shared by the games

Every action must identify the match, round, player, input it answers, submission
version, action number and deadline. Possible field names are `match_id`,
`round_id`, `seat_id`, `observation_id`, `artifact_digest` and `sequence`.
Here, a digest is a hash that identifies exact file contents. Verify the sender's
identity through the connection; do not trust a player ID inside the message.
Reject repeated, late and wrong-round actions.

Only the mtx host holds signing keys and sends transactions. Model workers cannot
change the simulator or bypass trading limits. The existing mandate, meaning
the strategy's trading permissions and risk limits, still applies.

Record the software versions, starting market data, scenario rules, submissions,
limits, timings and failure rules before a match. Organizers can publish a hash
of the secret random seed and reveal the seed later. This proves it did not
change, but does not prove it was chosen fairly. Save inputs, actions and model
answers in a size-limited record that survives a restart. Replay the saved
answers: asking a GPU model again may produce different answers.

Keep simulated time separate from the show clock. In the first trial, all players
answer once per turn within a fixed real-time deadline. A late player takes no
new action. An organizer failure pauses or cancels the affected round under
published rules. If a trade's result is unknown, check the recorded transaction
result before retrying it or advancing the official game clock.

In shared markets, players see the same starting state for each turn. Apply their
orders in a rotating order fixed before the match. This is an explicit priority
rule; it does not make the trades happen at the same instant.

Spectator updates need numbered messages and a full current view after reconnect.
Separate public information, player-private information and referee information.
Build the display from the saved match record. Never give spectator clients
direct access to simulator controls or future prices.

Set maximum counts and sizes for players, turns, orders, chain-data requests,
model text, messages, waiting work, saved data and retries. Numbers in these
drafts are starting points for rehearsals, not measured capacity. Measure model
response time, simulation time, disk writes, memory and network traffic before
promising a player count or match duration.

## What belongs where

mtx provides reusable simulation, order checks, trading, accounting, scoring and
replay. Bot Shot provides registration, GPU and model hosting, brackets, audience
screens, commentary and event rules.

Keep private strategies, models trained on private data, wallet identities,
production money allocations and deployment records outside this public repo.
Use made-up players and explicit settings in public examples and tests.

Start with Fine Print's separate markets or Secret Ingredient's strategy-building
game. Then add spectator trade requests if audience participation matters. Shared
markets, team-wide accounting and on-chain payouts are separate steps. All first
versions use play money. Paid audience actions, wagers and prize payments are
outside the mtx work proposed here.
