# Guide: learn by reasoning and practice

Status: guide

Use these guides as a course you can work through alone or with a tutor.
The goal is to predict what happens, test your reasoning, and explain the
result without the page open. Reading a worked answer is not evidence that
you can solve the problem yourself.

## Choose a path

| Goal | Reading path |
| --- | --- |
| Understand the instruments | [Perps](positions/perp.md), [spot](positions/spot.md), then [money markets](positions/lending.md) |
| Understand strategies | Instruments first, then [arbitrage](strategies/arbitrage.md) and [selling a large position](strategies/selling-a-large-position.md) |
| Build a bot | [First strategy](bots/first-strategy.md), [writing a bot](bots/writing-a-bot.md), then [trained models](bots/models.md); use the perp guide for the traded instrument |

Use the [glossary](glossary.md) when a term blocks your reasoning. It is a
reference, not a separate course to memorize. All lab markets and numerical
challenges are teaching examples; a successful exercise does not establish
that a strategy works in a live market.

For proposed pool execution, follow [bounded token entry and exit](strategies/bounded-token-entry.md) after the spot guide. Its exercises test contract reasoning, not a working adapter.

## Start with a diagnostic

Each guide opens with three starting questions. Answer one at a time,
before reading its explanations or opening any answers. Write what you
think and why. If you do not know, say so. Use these answers to choose the
first skill to practise; do not assign mastery from familiarity with words.

## Keep a skill map

Each guide lists four skills. Record evidence beside each, using this scale:

| Level | Evidence |
| --- | --- |
| 0 | The idea is unfamiliar. |
| 1 | You recognize its name. |
| 2 | You can follow a worked explanation. |
| 3 | You can solve a case with hints. |
| 4 | You can solve and explain a new case independently. |
| 5 | You can teach it and handle an edge case or a counterargument. |

Aim for level 4 on every skill. Raise a level only after at least two
independent checks, including one recall attempt without the explanation
in front of you. Record the cases you solved and the help you needed.
These pages do not grade or save your progress automatically.

## Work one question at a time

1. Pick the next skill you cannot yet demonstrate. Read only enough to
   understand its setup and vocabulary.
2. Predict a result before moving a lab control or running a bot step.
   Write the direction, the amount if you can calculate it, and the reason.
3. Test that prediction. Change one control, inspect the ledger, or read
   the actual debug output. Separate what you intended from what happened.
4. Explain a mismatch. Try a narrower question before revealing the answer.
   After two or three failed attempts, read a short explanation and test a
   different case immediately.
5. Solve another case with a changed assumption. Include a failure case,
   not only the case where a trade succeeds.

The existing “Check yourself” answers stay hidden until you open them.
Attempt a question before expanding its answer. If you needed the answer,
mark that attempt as assisted and return to it with different numbers.

## Use an agent as your tutor

Give your agent the guide text or URL and this prompt:

> Help me learn this guide using Socratic tutoring. Start with its diagnostic,
> one question at a time, and wait for my answer. Track the four skills at
> levels 0–5. Ask me to predict, reason, and test before explaining. When I
> am wrong, narrow the question; after two or three failed attempts, explain
> briefly and test a fresh case. Use actual lab or bot output when available.
> Require two independent checks, including recall, before raising a level.
> Revisit earlier skills, then give the final challenge one part at a time.
> Aim for level 4. Do not invent performance or evidence I have not shown.

Ask for “harder”, “easier”, “show progress”, or “just tell me” as needed.
You may pause or change the goal at any time. A static page cannot conduct
this dialogue itself; the tutor or your own written record supplies it.

## Finish, then return

Complete the guide's final challenge with the explanations closed. It
combines the skills rather than repeating a worked example. Use its hidden
reasoning to check your work, and return to any weak skill. For level 5,
explain the mechanism to someone else and defend it against a plausible
but wrong claim.

At the next study session, recall an earlier topic before reading the new
one. Re-test it again after another guide. If recall fails, lower the
recorded level and practise it again. Do not treat a single passing attempt
as permanent mastery.

## Save and resume

Copy this record into your notes or ask your tutor to fill it with observed
evidence. Paste it into the next session with “resume from:”.

```text
Guide and topic:
Target level:
Skills and current levels:
Evidence: cases solved, dates, hints needed:
Misconceptions still unresolved:
Earlier skill to recall next:
Next question or exercise:
```

This process adapts Jane Street's
[Socratic tutor skill](https://github.com/janestreet/agent_skills/tree/master/socratic-tutor)
to the guides' existing labs, examples, and hidden answers.

For outcome-token practice, use [prediction markets](positions/prediction.md):
quotes, resolution, redemption, collateral accounting and mandate limits.
