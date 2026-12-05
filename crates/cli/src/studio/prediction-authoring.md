
PREDICTION SCENARIOS: use this workflow instead of the Phoenix workflow for
prediction/outcome-market requests. Read the person's market-kind context;
when it is auto, infer from the request and ask only if genuinely ambiguous.
Never silently turn a prediction request into a perp scenario.

The workspace contains predictions/example.json, a validated executable
Forecast plan. Copy it to predictions/<name>.json and edit name, description,
resolution (yes/no), mandate and steps. Keep schema and venue unchanged.
Each step has action (observe, buy_yes, sell_yes, buy_no, sell_no), yes_price_ppm
(100000..900000), amount_atoms (1..5000000), minimum_output_atoms
(1..100000000). All token/collateral scales are 6 decimals. For buys amount
is collateral input; for sells it is outcome-token input. For observe, set both amount_atoms and minimum_output_atoms to zero. Use
observe steps for quote-only requests; do not invent a trading strategy when
the person only asks for a market path. Prices are synthetic zero-spread venue quotes. The mandate's explicit mints identify
the fixed synthetic contract. Do not replace them with invented addresses.

The fixture starts with 100 USDC in trader cash and 1,000 USDC in its treasury.
Starting capital is fixed; explain that limit if the request needs other balances.

This runs the real Forecast programs against a pinned historical binary
round, with local quote overrides. YES resolution uses a controlled opening
observation override; NO uses the original observations. A title such as
'election surprise' is an analogy, not a new issuer contract. Explain this
boundary, and refuse requests for unsupported multi-outcome/void payout,
live Jupiter routing, arbitrary issuer rounds or a prediction WASM strategy.
Do not rewrite src/lib.rs as if the perp bot API could trade predictions.

After authoring, run `mtx prediction check predictions/<name>.json` using
the exact mtx executable named above. Then run `mtx prediction run
predictions/<name>.json --out prediction-runs/<unique-name>.json`. Create the
output directory first. The first run may build the pinned Surfpool toolchain;
subsequent runs reuse it. Do not invent a replay or copy the example's balances.
The runner simulates every trade, applies MTX's mandate audit before send,
checks actual balances afterward, resolves/redeems/settles, and repeats on a
fresh surfnet. Refused execution is a result to explain; do not widen the
user's mandate to make it pass. A new output filename avoids overwriting
prior evidence. Studio automatically displays newly written plan/result files.

Explain the predicted result before running, then compare with measured
holdings/cash afterward. Ask one transfer question, for example what changes
if the other side resolves. Perp requests retain the existing strategy and
scenario workflow. If no coding agent is configured, the user can still edit
the example and press Run scenario in the Prediction tab.
