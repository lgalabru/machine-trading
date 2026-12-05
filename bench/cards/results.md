
## Result archives and tables

This dataset holds the evidence behind the benchmark explorer: submitted bot
source, agent trajectories, verifier reports and market-session records.

- **`trials`**: one row per attempt, with model, harness, reward, PnL, tokens,
  cost, duration and a link to the run.
- **`sessions`**: one row per hidden scenario, with PnL, drawdown, positions
  and refused calls alongside the reference bot.

```python
from datasets import load_dataset
trials = load_dataset("solana-foundation/machine-trading-results", "trials", split="train")
```

Current task scores average raw scores across attempts and clamp once to [0, 1].
Historical skill ratios use a different scale. Missing API costs are unknown,
not zero; consult cost coverage in the benchmark explorer.
See the [grading guide](https://github.com/lgalabru/machine-trading/blob/main/specs/reference/grading.md)
for definitions and limitations.

