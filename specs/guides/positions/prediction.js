// Teaching model only: equal token/collateral units, no fees or void refunds.
MT.register("prediction.payoff", (p) => {
  const cost = p.quantity * p.price;
  const payout = p.winner === "yes" ? p.quantity : 0;
  return {
    stats: [
      { label: "Cost", value: cost, format: "usd" },
      { label: "Redemption", value: payout, format: "usd" },
      { label: "Profit / loss", value: payout - cost, format: "+usd", tone: payout >= cost ? "good" : "bad" },
      { label: "Ending cash", value: 1000 - cost + payout, format: "usd" },
    ],
    note: "A quote does not settle the contract. This calculation assumes the chosen winner has been resolved and redeemed.",
    panels: [{
      title: "Profit if you paid a different entry price",
      x: { label: "Entry price", format: "usd" },
      y: { label: "Profit / loss", format: "+usd", zero: true },
      series: [{ name: "Profit / loss", points: [[0, payout], [1, payout - p.quantity]], fill: "sign" }],
      dots: [{ x: p.price, y: payout - cost, label: "Chosen entry" }],
    }],
  };
});
