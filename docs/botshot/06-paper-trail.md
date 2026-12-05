# Paper Trail: detect secret events from trading records

State: discussion
Authors: astra · Started: 2026-12-03

## What mtx already has

Models read transactions to guess company events, keeping only a small case
file. mtx's [simulated traders](../reference/actors.md) already include informed traders,
decoys and random traders. Some reference bots may be told who these traders
are. Ordinary detective entries must never receive that list. We still need
prediction scoring and a way to restart models with only their case file.

## A simpler first version

Start with simulated participants and three companies. Each company has exactly
one of four event labels, including no event. Choose events before the round;
simulated traders get imperfect clues about them. Models predict but do not
trade. A live prediction heat map keeps the main spectacle without needing a
large human crowd.

Set the case file to at most 1,024 bytes. This is a game rule, not a limit derived
from transaction size. Account storage and transaction space are different
things. Publish the file format. Copying it to an on-chain account can come later.

## What to add to mtx

Add a task that sends a limited slice of trading records each turn and accepts
probabilities plus the next case file. It should score predictions without
inventing trading orders. Start each model call fresh with only its unchanged
weights, current input and previous accepted file. No saved conversation,
files or other hidden memory may carry between calls. A separate GPU service
must enforce this for GPU models.

Represent probabilities as whole numbers totaling 10,000 per company. Reject
negative values, missing labels and totals other than 10,000. Use the Brier
score: for each label, square the difference between its probability and the
actual result, which is one for the true label and zero otherwise. Sum those
errors, average across companies and turns, and report `1 - error / 2`.
The result ranges from zero to one. All turns count equally, so being correct
early helps for longer. Start with equal probabilities. Missing or invalid
updates keep the previous valid prediction and increase a separate error count.

Either omit extra chain queries or restrict them to records already revealed.
They must not expose future results, trader roles or hidden labels. Accept a
case-file update only if it names the current file version, and never apply the
same update twice. Start with 120 turns, 65,536 bytes of input per turn and one
update per player per turn. Publish how excess input is reduced.

## What Bot Shot handles

Bot Shot handles heat maps, audience roles and any future insider lottery.
Leave insider busting out initially: it changes the game by making model guesses
affect human profits. Adding it requires verified participants, choices locked
before reveal and different views for each role.

## Checks and open questions

Test hidden identity leaks, future queries, restarts, oversized files, invalid
probabilities and repeated writes. Compare equal guesses with a well-informed
reference. Changing wallet IDs should not erase all useful learning.

Save some combinations of simulated trader types for final tests, not just new
random seeds. First show that models can distinguish informed trades from decoys
and learn more than price history alone reveals. Synthetic clues may still fail
to resemble human behavior; a crowd version needs its own testing.
