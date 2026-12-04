# Earnings Call: buy answers before other traders hear them

State: discussion
Authors: astra · Started: 2026-12-03

## What mtx already has

Agents buy early answers from an evasive executive and trade before public
release. mtx has scripted markets and informed simulated traders. It lacks
question auctions, private answer schedules and an executive model guaranteed
to tell the truth. A second model acting as referee cannot guarantee truth either.

## A simpler first version

Use a fixed set of hidden company facts and allowed questions. Each question
has an approved answer or refusal. A model may reword an answer only if the
new wording can be checked; keep the official answer attached. Use templates
if checking is unreliable. This keeps the game about buying and interpreting
information rather than tricking a model into revealing everything.

Start with three companies, four analysts and six rounds. Winners hear answers
three game turns early. Set the screen countdown from the chosen turn length.
An organizer delay must not shorten the winner's trading advantage.

## What to add to mtx

Record each answer's question ID, exact facts and answer hashes, private
recipients, private release turn and public release turn. Keep unreleased facts
referee-only. Deliver messages through a size-limited connection to the model
service. Replay saved answers instead of generating new wording. Market data
and chain queries must not leak future answers through hidden scenario details.

Add an auction where bids remain private until closing. Reserve bid money,
allow one bid per player per question slot, and use recorded randomness to
break ties. The winner pays their bid; others get their reserved money back.
Repeating a payment request must not charge twice. If organizers cannot provide
a valid answer, refund the bid and cancel that information window for everyone
before trading resumes.

Set the final asset value from the hidden company facts, not from the last
trade. If the venue cannot pay out at that value, the trial can simply value
simulated holdings at it, provided this is stated clearly. A small final trade
must not change the payout. Subtract question costs from trading profit.

## What Bot Shot handles

Bot Shot handles questions, approved wording, narration and auction screens.
Delay private answers on the spectator stream, or wait for public release.
Otherwise teams watching the broadcast can see them too. Leave paid spectator
question slots until trade checks and accounting work.

## Checks and open questions

Test answer leaks in logs and reconnects, repeated bids, insufficient money,
failed answer generation and release exactly at turn boundaries. Saved inputs
and answers must reproduce trades and scores. Compare agents asking no questions,
random questions and well-chosen questions.

Some questions may add no useful information; others may reveal everything.
Measure each question's value before allowing free text. If open-ended questions
are essential, define allowed disclosures in rules software can check. Breaking
those rules invalidates the round's fairness; it is not just colorful dialogue.
