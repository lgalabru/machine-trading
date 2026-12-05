# Quant pitfalls, translated into task design

Quant finance spent decades learning why backtests lie. Every lesson
applies to agent tasks, usually more strongly, because an agent can iterate
faster than any researcher.

## Contents

- Overfitting and multiple testing
- Contamination and look-ahead
- Statistical power with few scenarios
- Choosing metrics
- Reliability across trials
- RL reward design

## Overfitting and multiple testing

- An agent that runs the practice set 50 times and keeps the best variant has run 50 trials. That is exactly the setting of the [Probability of Backtest Overfitting](https://papers.ssrn.com/abstract=2326253) (Bailey, Borwein, López de Prado, Zhu) and the [Deflated Sharpe Ratio](https://papers.ssrn.com/abstract=2460551). Expect practice scores to be optimistic relative to hidden scores.
- [Harvey, Liu & Zhu](https://www.nber.org/papers/w20592) argue that new factors should clear t > 3, not 2. Apply the same skepticism to small score gaps between bots.

**Design rules:**

- Score only on hidden scenarios, and keep practice disjoint from them.
- Track the practice-vs-hidden gap per agent. A large gap means overfitting, and that is itself a useful signal.
- Generate hidden scenarios from the same family but different seeds. Rotate them each release.

## Contamination and look-ahead

- Point-in-time data stops leakage from the dataset, but not from the model's weights. Backtested LLM returns collapse after the knowledge cutoff ([Profit Mirage](https://arxiv.org/abs/2510.07920), [Look-Ahead-Bench](https://arxiv.org/abs/2601.13770)).
- Snapshots carry state, not future prices, so a single snapshot leaks little. Replaying a **historical** price path (the May 2021 crash, the FTX collapse) leaks a lot.

**Design rules:**

- Prefer synthetic or perturbed paths over historical ones.
- If you replay history, use periods after the evaluated models' training cutoff, and re-snapshot regularly.
- Keep the scenario family's *ranges* public and its *draws* private.

## Statistical power with few scenarios

- PnL per scenario is noisy: the same bot scores differently on different draws. With n scenarios, the standard error of the mean score is about σ/√n.
- Back-of-envelope: if per-scenario scores have σ ≈ 0.3, then 3 scenarios give an SE of ≈ 0.17, which can't separate 0.5 from 0.8. Ten give ≈ 0.09, and 30 give ≈ 0.05.
- Sharpe ratios from short samples are badly estimated and inflated by serial correlation ([Lo 2002](https://rpc.cfainstitute.org/research/financial-analysts-journal/2002/the-statistics-of-sharpe-ratios)).

**Design rules:**

- Use 10+ hidden scenarios for an eval and 100+ generated ones for RL. Watch the verifier timeout: sessions run serially.
- Report per-scenario scores (`score_<name>`) as well as the mean, plus a bootstrap CI when comparing agents. Resample both levels: the hidden sessions (shared by every model) and each model's runs. Say which gaps the intervals don't resolve.
- Don't headline Sharpe on sub-hour sessions. Prefer normalized PnL with explicit risk gates.

## Choosing metrics

| Metric | Use for | Caveat |
| --- | --- | --- |
| Scoring, with reference and informed anchors | New-task headline reward | Follow `specs/reference/grading.md`; retain losses and enforce the strength band. Do not substitute a reference-ratio or hindsight score |
| Raw `pnl_usd` | Ranking strong bots | Scale differs by scenario |
| Disqualification count | Cheat or ruin monitoring | Must be 0 for honest bots |
| Max drawdown, CVaR ([Rockafellar–Uryasev](https://ideas.repec.org/a/rsk/journ4/2161159.html)) | Risk gates in longer sessions | Needs a per-slot equity curve |
| Win rate vs reference | Consistency | Hides the size of losses |

- Prefer **gates over blends.** "Score 0 if liquidatable" is clearer and harder to game than "PnL minus λ·drawdown" with a tuned λ.
- Always publish baselines: nop (0), buy-and-hold or a naive strategy, the reference (0.5 before penalties in the current scorer), and the informed anchor (1 before penalties).

## Reliability across trials

- Agents are stochastic. Run k ≥ 3 trials per agent (`harbor run -k`).
- τ-bench's pass^k (success on all k trials) shows reliability collapsing with k: GPT-4o fell to ~25% at pass^8 on τ-retail ([Sierra](https://sierra.ai/blog/benchmarking-ai-agents)).
- For trading, a useful analogue is the fraction of trials whose bot beats a threshold (for example, a reward of 0.5).
- Separate the two sources of variance: environment variance (scenario draws; fixed by using the same hidden set) and agent variance (k trials).

## RL reward design

- **Reward only what you want.** Final PnL, or per-step mark-to-market PnL (which telescopes to final PnL), keeps the optimal policy intact. Bonuses like "placed an order" or "used the SDK" are non-potential shaping and change the optimum ([Ng, Harada & Russell 1999](https://mlanthology.org/icml/1999/ng1999icml-policy/)). Agents will spam orders.
- **Generate procedurally.** Procgen agents needed hundreds to thousands of levels to generalize ([Cobbe et al.](https://arxiv.org/abs/1912.01588)). A family with seeded draws is the trading equivalent.
- **Hold out, and rotate.** Train on one seed range and evaluate on another. Public static sets decay: OpenAI retired SWE-bench Verified over contamination and flawed tests ([OpenAI, 2026](https://openai.com/index/why-we-no-longer-evaluate-swe-bench-verified/)).
- **Use a curriculum.** Order difficulty with single-leg crashes before two-leg ones, then non-recovering crashes, then reactive counterparties. Go from liquid markets to thin ones, and from spot to perps.
- **Determinism.** Same bot plus same scenario must give the same PnL. Verify by re-running the oracle. Before 0.9.0, machine-trading's market-making sessions didn't: the grader's maker reacted to the bot in real time, and the same reference made $19.6 in calibration and $49 in a Harbor check. Since 0.9.0 the world is lockstep: the grader produces each step's blocks (Surfpool's manual block production), runs its own traders, then hands the bot the step and waits for its `done` (`mtx-turn-1`); the legacy reference-ratio oracle scored skill 1 to the cent. Tasks use the current scorer; verify identical outcomes, not that legacy score. It costs a latency race inside a step. Two things it needs: sends held to the bot's turn (the guard refuses them while the world moves), and an RPC where executed means final (Surfpool reports no status for a transaction that executed after the last block, so the guard finds it with `getTransaction`).
