<div align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/lgalabru/machine-trading/main/docs/assets/banner-github-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/lgalabru/machine-trading/main/docs/assets/banner-github-light.png">
    <img alt="Machine Trading" width="100%" src="https://raw.githubusercontent.com/lgalabru/machine-trading/main/docs/assets/banner-github-light.png">
  </picture>
</div>

**Machine Trading is a workshop for researching trading strategies and evaluating
AI models on Solana.** Design a strategy, test it against simulated markets,
and inspect how it behaves.

[GitHub repository](https://github.com/lgalabru/machine-trading) ·
[Explore benchmark results](https://lgalabru.github.io/machine-trading/bench/) ·
[Documentation](https://lgalabru.github.io/machine-trading/)

The benchmark gives coding agents a trading objective, market interfaces, risk
constraints and practice scenarios. Each agent builds a bot, which is then graded
on hidden scenarios against an offline copy of Solana mainnet. Real protocol
programs, transaction costs and task-specific risk rules shape the evaluation.
Published strategies and trajectories let you inspect how each result was produced.
These are simulated markets, not live-money trading results.

## Run the benchmark with Prime

This package exposes Machine Trading as a **Verifiers v1 taskset**. It reuses
immutable Harbor tasks, including their instructions, images and isolated
graders. The default taskset includes all seven trading challenges.

Use Prime for evaluation and training experiments. Start with the
[benchmark development guide](https://github.com/lgalabru/machine-trading/blob/main/docs/reference/development.md)
for setup and the [grading guide](https://github.com/lgalabru/machine-trading/blob/main/docs/reference/grading.md)
for score definitions. Browse completed model runs in the
[benchmark explorer](https://lgalabru.github.io/machine-trading/bench/).

## Configuration and evaluation boundaries

Keep the upstream timeouts, resource requests and separate verifier enabled.
The taskset rejects overrides that disable isolation or time limits. The evaluator
must supply `MTX_EVAL_SEED` as a secret available only to verification. Never put
it in task data, agent environment variables or a public evaluation configuration.

Hosted execution needs sandbox access and inference credentials. Publishing or
installing this package does not start a paid evaluation. Hosted score and sandbox
parity with Harbor have not yet been established; initial hosted runs are
integration checks, not official benchmark results.

## Related resources

- [Harbor dataset](https://hub.harborframework.com/orgs/solana-foundation/datasets/machine-trading): published tasks and leaderboard.
- [Hugging Face results](https://huggingface.co/datasets/solana-foundation/machine-trading-results): result archives and trial/session tables.
- [Source package](https://github.com/lgalabru/machine-trading/tree/main/bench/prime): adapter code and validation checks.
