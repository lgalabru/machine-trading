# Stop Hunt: attack another trader with a limited budget

State: discussion
Authors: astra · Started: 2026-12-03

## What mtx already has

Each team brings a Trader and a Hunter that tries to liquidate the other team's
Trader, meaning force its position to close after losses. The
[actor library](../reference/actors.md) already has hunters, informed traders and
liquidators. These built-in actors have trusted simulator access that players
must not receive. The [session loop](../../crates/grader/src/session.rs) runs
one entrant in its own market.

## A simpler first version

Have players face built-in hunters first. Give two entries identical scenarios,
then swap the random seeds for a second leg. Rank remaining account value after
fees. A liquidation ends the leg and fixes its final account value. This gives
the split-screen knockout show without first building player-controlled hunters.

To discourage never opening a position, test one of two rules: require a minimum
position during an announced window, with an emergency exit rule; or start both
traders in the same position and forbid taking on more borrowing. Do not apply
both by default. If the task is simply protecting money, staying out should be
allowed.

## What to add to mtx for player-controlled hunters

Give each hunter a verified player identity, allowed markets, starting assets,
total trading budget, maximum order size and limit on open orders. Hunters place
ordinary checked orders. They cannot change prices directly, advance time,
create assets or read an opponent's private information.

Track both total value traded and maximum loss as separate limits. Buying and
selling an asset back must not reset the total trading budget.

Run the two markets on the same scenario and turn schedule. Each turn, read both
markets, collect actions, apply the published ordering rule, advance the markets
and value accounts. Reverse action priority in the second leg to test whether
it favors one role. Start with four players across two markets and one list of
actions per player per turn.

Record proof of liquidation: the transaction, remaining money backing the
position, remaining debts and whether the account is bankrupt. A risk-rule pause
or failed order is not proof. Value unfinished positions by a published end-of-
match rule rather than treating them as worthless.

## What Bot Shot handles

Bot Shot handles teams, brackets, clocks, health bars and GPU hosting through
[Fine Print's interface](07-fine-print.md). Show account health and remaining
attack budget. Delay the broadcast if it would reveal private positions.

## Checks and open questions

Try unauthorized price changes, account changes, self-funding and budget resets
through buy-and-sell loops. Test simultaneous liquidations, timeouts, negative
balances and a crash before the final transaction result is saved. Identical
bots swapping roles should not show an unexplained lasting advantage.

Try different attack budgets and amounts of available market liquidity. A hunter
might always win in a thin market and never matter in a deep one. Add player
hunters only after finding settings where attacks sometimes succeed and their
trades demonstrably cause the liquidation.
