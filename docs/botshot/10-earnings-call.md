# Earnings Call: trade on controlled information release

State: discussion
Authors: astra · Started: 2026-12-03

## Problem and existing foundation

Agents buy early answers from an evasive executive and trade before public
release. mtx has scripted markets and informed actors, but no question auction,
private disclosure schedule or truth-constrained language model. A referee model
cannot by itself guarantee that an arbitrary answer is truthful and fair.

## Recommended revision

Start with a finite set of hidden company facts and a menu of admissible
questions. Each question maps to an approved answer or a permitted refusal.
A language model may paraphrase approved text only if its output is validated;
the authoritative structured answer remains attached. Start with templates
if paraphrase validation is unreliable. This keeps the trading and information
auction central rather than turning the event into a jailbreak contest.

Use three companies, four analyst seats and six rounds in the pilot. Give
auction winners an early answer for three logical turns. Define presentation
seconds from the configured turn cadence. An organizer delay must not silently
shorten the economic information advantage.

## Missing reusable mtx work

Add a scenario disclosure event: fact-set digest, question ID, answer digest,
private recipients, private release turn and public release turn. Facts remain
referee-only until their authorized release. A bounded external observation
channel delivers messages to the model adapter. Replay uses the recorded answer,
not a newly generated paraphrase. Ordinary market observations and RPC methods
must not expose the future answer indirectly through scenario metadata.

Add a sealed question-slot auction with bid reservation and deterministic
seeded tie-breaking. Bind bids to seat and round; accept at most one bid per
seat per slot. Winners pay the published first-price amount, losers release
reservations, and duplicate settlement is a no-op. If an organizer cannot
produce a valid answer, refund the bid and void that slot's information window
for all seats before trading resumes.

Specify terminal valuation independently of executable last trade. A hidden
company state determines the final reference price. If a venue cannot settle
that contract directly, implement the pilot as marked simulated inventory and
state that choice explicitly. A thin end-of-round trade cannot alter settlement.
Do not reuse trading PnL without subtracting question payments.

## Application responsibilities

Bot Shot owns question entry, approved language generation, narration and
auction UI. Spectators should receive private answers only on a delayed stream
or after public release. Showing them immediately while teams watch the same
broadcast destroys the proposed information advantage. Paid spectator question
slots are deferred until the core admission and accounting rules work.

## Acceptance and next experiment

Test answer leakage through logs and reconnects, duplicate bids, insufficient
funds, failed answer generation and boundary-turn releases. Verify identical
inputs and recorded disclosures reproduce fills and scores. Compare no-question,
random-question and informed analyst baselines.

## Risks and open questions

Questions can be economically redundant or reveal everything at once. Measure
marginal value across the approved question menu before allowing free text.
If open-ended interrogation is essential, define legal disclosures as a
machine-checkable policy and treat a policy breach as a round integrity failure,
not an acceptable model quirk.
