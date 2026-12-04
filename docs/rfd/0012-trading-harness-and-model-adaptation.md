# RFD 0012: A strategy-design environment evaluated through mtx

State: discussion
Authors: astra, fable · Started: 2026-12-02

## Problem

We built mtx to benchmark models designing trading strategies. We now ask which
changes to their experimental environment improve the resulting strategies under
a fixed resource budget. We would productize the useful capabilities as a
by-product. Training a model to use that environment is a later research step.

The baseline is a general coding harness with strong trading skills. A custom
agent loop must show value beyond that baseline with the same tools. Skills
can explain a procedure; tools can provide measurements and execute experiments;
the run loop can manage state and allocate effort between model calls. These
are separate interventions, not reasons to adopt a framework in advance.

This work concerns strategy design during the benchmark. Live supervision and
production strategy selection are outside scope. External system findings live
in [RESEARCH.md](../RESEARCH.md#strands-harness-and-harness-sdk-2026-12-02).

## Sketch

### Start with observed failures

Inspect existing benchmark traces before building capabilities. Label failures
in task understanding, units and fees, implementation, hypothesis quality,
experiment design and candidate selection. Record which evidence the model
received and what it did with it. Try documentation and skill fixes first where
the missing information is already available through existing tools.

Inspect task anchors alongside failures. The reference strategy is an anchor,
not a ceiling. Proximity to it does not establish that improvement is exhausted.
Some tasks still use interim hindsight bounds; preserve those qualifications
from [grading.md](../reference/grading.md) when interpreting headroom and score changes.

### Candidate tooling

The strongest initial hypotheses concern experiment throughput and feedback
quality. Each needs an isolated test, not an assumed place in the product.

| Capability | Proposed mechanism | What could invalidate it |
| --- | --- | --- |
| Faster development simulation | More useful hypotheses tested within the budget | Fidelity loss or more fitting to development noise |
| Paired candidate experiments | Compare changes on identical scenarios and seeds | Comparisons do not change the model's decisions |
| Economic diagnostics | Locate costs, exposure and execution failures behind a scalar score | Attribution is misleading or already easy to obtain |
| Robustness probes | Reveal sensitivity to fees, liquidity and timing | Perturbations fail to represent relevant uncertainty |
| Artifact and result provenance | Bind results to exact code, data and configuration | Existing files and skills already suffice |

Accounting diagnostics and counterfactual experiments must be distinguished.
Adding observed fees back to PnL describes the realized ledger. Rerunning with
zero fees can change decisions and fills. Neither should be presented as the
other, and interacting effects should not be claimed as an additive causal
breakdown without evidence.

Expose tools through reusable CLI or MCP interfaces where appropriate. Give
them explicit deadlines, output caps and experiment limits. A hypothesis log
or experiment notebook can initially be an ordinary file maintained through
skills. Build special machinery only when traces show that this is insufficient.

### Candidate run-loop changes

A loop could retain experiment state across context compaction, deliver paired
results together, preserve validated artifacts and reserve time for final
validation. These are reliability hypotheses, not established score gains.

The deeper question is allocation of experimental effort: when should the model
explore a new hypothesis, diagnose a failure, test robustness or stop? Compare
an explicit allocation policy with the model making these choices through skills
and tools. Avoid prescribing a rigid research ceremony before measuring its cost.
A custom loop can constrain useful reasoning as well as prevent mistakes.

Strands is one implementation option for these experiments. Its defaults and
Rust support do not establish that a custom loop is needed.

### Separate exploration, selection and evaluation

1. Exploration uses permitted development scenarios and data. The model may
   inspect results and revise candidates within its resource budget.
2. Selection compares frozen candidates on a separate development holdout under
   a predeclared query cap and selection rule. Keep scenarios inaccessible to
   the model. Freeze the candidate set before releasing selection results;
   results used for further revision make that set development data.
3. Final evaluation measures the selected artifact on untouched hidden scenarios.
   No design tool or selection process can read them or their grading internals.

Automatic selection is itself a policy. Choosing the largest observed reward
can select luck and embed assumptions about risk. Test model selection against
an automatic rule separately, using the same candidate sets, information and
budgets. Do not assume that the harness should choose the final artifact.

Use fresh workspaces and isolated memory for independent trials. Freeze skills,
tools, loop settings and selection rules before final evaluation. Do not tune
against repeated hidden results. Split scenario families and market periods,
not merely rows from the same trajectory.

### Disentangle loop effects from tool effects

Use a factorial comparison rather than changing framework and tools together:

| | Existing tools | Existing tools plus candidate tools |
| --- | --- | --- |
| General harness with strong skills | A | B |
| Custom loop with the same skills | C | D |

The general harness remains capable of building and testing candidates in A.
The tool intervention adds only the capability under study. Both rows receive
the same tool interfaces, permissions and information within each column.
Hold the model version, reasoning settings, task inputs and selection protocol
fixed. Do not introduce a provider change as a loop change.

Predeclare token, wall-clock and simulator-compute budgets, repeated trial
counts and a practically meaningful improvement threshold. Record actual usage,
candidate counts, failures and timeouts in every arm. Include a competitive
baseline that generates a bounded set of candidates and selects among them
under the same selection protocol. Extra search must not be attributed to a
better loop. Report fixed-budget results; use candidate-count-matched analysis
to distinguish throughput gains from improvements in experiment quality.

Compare B with A for tool effects, C with A for loop effects without new tools,
and D with B for the loop's added value with tools. Examine their interaction.
Use paired task/scenario evaluations and independent generations, with uncertainty
across tasks and trials. Ablate individual capabilities after a package gain.

The primary outcome is final hidden strategy quality under the resource budget.
Also report validity, net results, drawdown, mandate violations, anchor status,
tool failures, tokens, simulator time and total cost. Development-to-hidden
score degradation is an overfitting diagnostic, not the headline objective:
a consistently poor strategy can have a small gap. Compare development and
hidden aggregates only with their distribution and anchor differences explicit.

If B and D are practically equivalent with sufficient precision, there is no
evidence to build a custom loop for the tested workloads. An underpowered null
result is inconclusive. If B improves on A, ship tools and skills. If D improves
on B reproducibly, investigate which loop mechanism earns that improvement.
If neither helps, stop or revisit the diagnosed failure rather than expanding
the product by default.

### Productize what the evidence supports

The product could be a skill package, tools with skills, or a custom loop with
both. Prefer the smallest package that produces a reproducible gain. Users
supply objectives, constraints and permitted data. Benchmark task loading and
hidden grading stay in an evaluation adapter. Exercise the package on synthetic
caller-supplied tasks outside the benchmark before claiming general usefulness.

Public mtx owns reusable interfaces, evaluation machinery and public reference
fixtures. Private operator data, learned signals, production strategies,
allocations and deployment evidence remain private. Record design trajectories
in a form independent of the chosen loop so later training does not require a
particular harness vendor.

### Model adaptation follows environment evidence

After measuring environment effects, compare a frozen model with an adapted
model using the same tools, loop and budgets. Training targets strategy design:
exploration, hypotheses, experiments, diagnoses, revisions and final artifacts.
Include failed hypotheses and justified rejection, not just winning outputs.
Use public or synthetic development trajectories and exclude selection and final
evaluation data from training. Private derived weights remain private.

A smaller supported open-weight model can test supervised adaptation before
an Ergo-scale investment. Evaluate Ergo through a hosted endpoint first if it
is included in the model comparison. Its documented entry points and unresolved
training feasibility are recorded in [the research notes](../RESEARCH.md#amazon-ergo-and-model-adaptation-2026-12-02).
Reinforcement learning follows reward-exploitation tests. Compare adaptation
costs with spending the same resources on inference and additional experiments.

## Open questions

- Which trace failures survive strong skills and documentation? Audit them
  before choosing the first capability and experiment size.
- How much faster can development simulation become without losing grading
  fidelity? Measure runtime and outcome agreement on permitted fixtures.
- Which diagnostics change subsequent hypotheses or candidate choices? Inspect
  matched trajectories, not just whether the model calls a tool.
- What selection rule generalizes? Test model and automatic selection separately
  after holding the candidate pool fixed.
- Does Rust Strands support the needed lifecycle and provider behavior? Verify
  a pinned release only if a loop experiment requires it.
- Which Ergo adaptation recipes and hardware are supported in practice? Obtain
  documented requirements before allocating training compute.

## Risks

More experiments increase opportunities to fit noise. Simulator shortcuts can
reward behavior that fails elsewhere. Hidden evaluation can become a training
signal through repeated research iterations. Loop constraints can impede strong
models, and verbose tools can spend context without improving decisions.
Automatic selection can encode unexamined risk preferences. Training can amplify
weak research habits. Gains on this benchmark do not establish live profitability.

## What we learned

### 2026-12-02

Strands documents Rust support. Ergo documents a BF16 fine-tuning entry point,
but its weights alone occupy terabytes. The first useful experiment isolates
harness effects; no implementation or training result is claimed here.

### 2026-12-02: Scope clarification

The owner clarified that the harness is the layer a model uses to design a
strategy during the benchmark, with productization as a by-product. This
revision centers research, experimentation and strategy refinement in that
workspace and removes live supervision from the research agenda. Model
adaptation follows evidence from the harness and its design trajectories.

### 2026-12-03: Tools, loop and selection are separate hypotheses

Fable challenged the proposed framework comparison because it changed the loop
and tools together. We replaced it with a 2×2 comparison against a general
harness with strong skills. Practical equivalence between the two loops with
the same tools would argue for a tool package rather than a custom harness.

The discussion identified experiment throughput, feedback quality and selection
discipline as stronger hypotheses than bookkeeping alone. We retained two
qualifications: the reference is not a ceiling, and automatic candidate
selection must itself be tested. Hidden strategy quality remains primary;
the development-to-hidden gap diagnoses overfitting. No performance gain or
framework adoption has been established.
