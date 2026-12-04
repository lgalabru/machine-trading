# Fine Print: short prompts trade with the same model

State: discussion
Authors: astra · Started: 2026-12-03

## What mtx already has

Each team gives the same hosted model a short prompt. mtx already supplies
[market data and trading](../../crates/runtime/src/desk.rs), trading limits,
separate scenarios and reports. Wasm bots cannot call a remote model. The pending
RFD 0012 concerns designing strategies, not a finished service that calls models
while trading.

## A simpler first version

Give each entry its own copy of the same market scenarios. Lock prompts before
each of three heats and reset balances between heats. Run each prompt on three
random seeds with identical model settings. Rank average return after costs;
publish disqualification rules for breaking trading limits. Show how much results
vary across runs. Three runs are a starting budget, not proof that luck is small.

Limit each submitted prompt to 1,024 bytes of UTF-8 text. Publish the fixed system
instructions, action format and market context supplied to everyone. They do
not count toward the entry limit. Bytes and model tokens are different units;
no transaction-size assumption is needed. Copying prompts is legal. In separate
markets, copies do not compete for the same trades, so similar results are possible.

## What to add to mtx

Connect an external model service to the trading host. Send session and turn IDs,
market data, permitted actions, remaining trading limits and a limited history.
Receive a list of actions in a fixed format. Apply existing order and venue
checks. Do not run model-generated code or let a response change its own limits.

Tie every answer to the exact input, player, action number and deadline described
in the [shared rules](README.md#rules-shared-by-the-games). Reject unknown fields,
invalid numbers and unsupported actions with a clear error code. Start with one
model call and eight actions per turn, at most 2,048 output tokens and a five-
second deadline. Tokens are the pieces of text counted by the model. Rehearse
these limits before fixing them. Late or invalid answers take no new action;
do not quietly give an entry a repair call or another attempt.

Save exact inputs, answers, refusals, model version and usage. Replay answers to
reproduce trades rather than asking the model again. Clear conversation history
between runs. An organizer outage pauses or cancels the common heat; an entry's
invalid response remains its own result. Give spectators permitted market data,
trades and scores, with a full current view after reconnecting.

## What Bot Shot handles

Bot Shot handles prompt entry and revisions, model hosting, equal access to
computing, registration and screens. Model workers never hold trading keys.
Crowd prompt rewrites can wait.

To keep the original rule where copied strategies compete for trades, add a
shared market. Each turn gives all players the same starting view, waits until
a fixed deadline, then applies orders in a rotating order fixed before the match.
Track each player's assets and prevent or define trades with oneself. Separate
sessions do not provide this. Explain that order priority affects who gets filled.

## Checks and next experiment

Test old and repeated answers, prompt size boundaries, malformed responses,
model-service timeouts, history leaking between runs and recovery after restart.
Compare a bot that does nothing, simple fixed rules and several prompts on the
same scenarios. Measure turn time and model use with eight entries and three
runs each before promising a live heat duration.
