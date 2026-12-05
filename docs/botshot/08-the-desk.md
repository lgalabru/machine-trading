# The Desk: manage a team of trading agents

State: discussion
Authors: astra · Started: 2026-12-03

## What mtx already has

Players hire, fund and retire agents. [Runtime controls](../reference/sidecar.md) already
cover starting, upgrading, pausing and removing strategies and changing trading
limits. [Shared risk proposals](../rfd/0009-shared-execution-risk.md) cover broader
capital protection. The [current design](../DESIGN.md) distinguishes transaction-
fee controls from full accounting for all holdings. We still need a team budget
and must verify which combinations of simulated markets and traders work together.

## A simpler first version

Start with four teams, three markets and four agents per team at most. Offer a
fixed set of public reference bots compiled as Wasm programs. Give each agent
its own simulated trading account, funded from its team's play-money budget.
Humans compete at choosing agents, amounts and timing. This does not require
continuous language-model calls. Later, a manager agent could use the same controls.

Run teams in separate copies of the same markets first. This lets us compare
allocations without also making teams move each other's prices. Test that the
available bots have distinct strengths and weaknesses. A reference bot is not
necessarily profitable in every kind of market.

## What to add to mtx

Add commands to hire, allocate money, retire and show status. Each command names
the match, team, command number and account version it expects. Reuse existing
control behavior where suitable, but do not give players the live control socket.
Hiring must reserve funds and start the account as one operation. If it fails,
return only funds known to be unused. Retirement stops new orders, cancels open
orders and closes or transfers positions under a published rule before returning
money. Pausing alone does not remove orders or positions.

Track free team money, assigned cash, money reserved for orders, completed
payments, debts, unpaid wages and current holdings. Use whole-number units of
the pricing currency. Moving money between agents must not create profit or count
an asset twice. If a holding cannot be valued, mark the score unavailable rather
than zero. Charge wages by game time, not computer processing time. Set aside
the next wage before a hire. Running out of money ends trading and starts orderly
cancellation; it does not erase positions.

Keep each agent's trading limits and check the shared team budget too. Simultaneous
commands cannot spend the same money. Save commands and accounting changes before
updating standings. These simulated accounts do not prove that live shared-wallet
trading is ready.

## What Bot Shot handles

Bot Shot owns agent choices, role names, player controls, wages and the broadcast.
mtx accepts explicit test rules and limits. Keep real production allocations and
private operator policies out of public examples.

## Checks and next experiment

Test simultaneous hires with too little money, repeated retire commands, partly
closed positions, old prices, wages during pauses and a restart during allocation.
Account balances and recorded costs must explain the team's total value. Compare
idle teams, fixed allocations and teams that react to events.

One dominant bot could make all allocation choices pointless. Rehearse changing
market conditions and specialized roles before building the player screens. Add
shared markets only after team accounting and the separate-market game work.
