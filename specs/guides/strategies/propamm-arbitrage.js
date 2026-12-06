// Synthetic teaching costs, not either venue's pricing formula.
MT.register("propamm.cycle", (parameters) => {
  const priceUsd = 100;
  const startingCashUsd = 1000;
  const transactionCostUsd = parameters.size === 0 ? 0 : 0.1;
  const notionalUsd = priceUsd * parameters.size;
  const costsUsd = notionalUsd * parameters.cost / 10000 + transactionCostUsd;
  const profitUsd = parameters.size * parameters.gap - costsUsd;
  return {
    stats: [
      { label: "Gross gain", value: parameters.size * parameters.gap, format: "+usd" },
      { label: "Combined costs", value: costsUsd, format: "usd" },
      { label: "Net profit", value: profitUsd, format: "+usd", tone: profitUsd > 0 ? "good" : profitUsd < 0 ? "bad" : undefined },
      { label: "Ending cash", value: startingCashUsd + profitUsd, format: "usd" },
    ],
    note: "A positive result still requires both legs to settle as expected.",
    panels: [],
  };
});
