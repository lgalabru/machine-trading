# Running a model in Hermes

Every model runs in the same agent, NousResearch's Hermes
(`bench/harness/mtx_hermes.py`, pinned by `hermes` in the Justfile), on
the same terms: the same instruction, a shell, files, a todo list,
subagents and code execution, no web, the task's time limit, one
reasoning effort when the batch names one (`effort`; left out, each
harness keeps its own default), and no memory or skills from any other
trial.

## 1. The key

Put the provider's key on the bench machine, in `~/.machine-trading.env`
(or the repo's `.env`), never in a task, an image or a commit:

| Provider | Variable | `api` | `upstream` |
|---|---|---|---|
| OpenAI | `OPENAI_API_KEY` | `openai` | `https://api.openai.com/v1` |
| Anthropic | `ANTHROPIC_API_KEY` | `anthropic` | `https://api.anthropic.com` |
| Google (Gemini API) | `GEMINI_API_KEY` | `chat` | `https://generativelanguage.googleapis.com/v1beta/openai` |
| OpenRouter (Meta, Kimi, GLM, NVIDIA, Inkling, ...) | `OPENROUTER_API_KEY` | `chat`, `reasoning = "openrouter"` | `https://openrouter.ai/api/v1` |
| Any OpenAI-compatible host (Together, Fireworks, a lab's own API) | any name, e.g. `TOGETHER_API_KEY` | `chat` | the host's API root |
| BlockRun on Solana (Anthropic, OpenAI, Google, xAI, GLM, Kimi, ...), paid per call over x402 | `SOLANA_WALLET_KEY`, a wallet's secret | `chat`, `pay = "x402-solana"` | `https://sol.blockrun.ai/api/v1` |

The keys never enter a trial. `just bench` starts a proxy on the bench
machine for the batch (`key_proxy.py`) that holds them, listening on the
docker bridge only. Any process in a container can read the others'
environments under `/proc`, so a key in the container would be a key the
agent could print into its trajectory. Instead each model (route) gets
its own token, and Hermes, in the trial's container, calls the proxy with
it; the proxy puts the key on the request it forwards. Harbor runs with
neither the keys nor the batch's secret in its environment.

A token is readable by the agent, so it is limited to what the agent may
do anyway: it opens its own route only, for the one model-call path
(`/responses`, `/v1/messages` or `/chat/completions`) and the route's own
model (any other `model` is refused), with only content-type, accept,
anthropic-version and feature `anthropic-beta` headers forwarded, and a
body limited to what Hermes sends for one answer (`body_policy.py`: an
allowlist of fields per API, the model's own tools only, no background or
stored responses, billing and fallback fields dropped, re-serialised from
the parsed JSON). It can
spend on that model while the batch runs; it can't reach another model,
another endpoint (files, batches, fine-tuning, admin, listings), another
account or project, or the proxy from outside the machine.

After the batch, however it ends, `just bench` searches every file of the
batch for every key, raw, URL-encoded and base64: a clean search writes
`.scan-passed`, which `just publish` requires; a hit, or a file it can't
read, quarantines the batch (`.quarantined` lists them): rotate the key
and don't share the batch.

Models in their native harness (`native:<model>`, Claude Code and Codex)
still take their key inside the container, as before; the search covers
their files too.

### A wallet instead of a key: BlockRun over x402

[BlockRun](https://blockrun.ai)'s Solana gateway serves every family's
models with no account and no API key: it is paid per call, in USDC, over
[x402](https://www.x402.org). The `blockrun-*` models in `models.toml` run
through it. The proxy holds a Solana wallet's secret in place of a key
(`SOLANA_WALLET_KEY`: base58, as the BlockRun SDK and Phantom export it, or
solana-keygen's JSON array) and pays for each call itself
(`x402_solana.py`, standard library only):

1. it sends the call unsigned; the gateway answers 402 with a quote (the
   USDC it wants, its fee payer, a recent blockhash), or answers it outright
   for a free model;
2. it checks the quote: the `exact` scheme, USDC on the route's network, an
   amount within the route's `max_usd` a call (5 by default) and within the
   batch's budget, `MTX_X402_BUDGET_USD`, when set;
3. it signs a USDC transfer for exactly that amount, the gateway's
   facilitator as fee payer, and sends the call again with it in
   `PAYMENT-SIGNATURE`; the answer is relayed as for any other route.

A refused payment is signed again, on a new quote, only when the gateway
proves nothing was broadcast (a nonce replay, an underpaid or expired
quote), never after settlement began; a 5xx to a signed call is sent once
more with the same signature, which settles at most once, and so is a
signed call whose connection fails before any answer. After a signature
has gone out, no answer the agent's client would retry on its own (408,
409, 429, any 5xx, or no answer at all) reaches it as such: each retry
would be a new call, paid again. It gets 424 with `x-should-retry: false`
instead, and the ledger keeps the charge, unless the gateway's answer says
nothing was charged (`payment_status: not_charged`). Each payment is logged in the batch's `proxy.log` (route, USD, the
batch's running total), and the budget counts the preflight's calls too:
`just bench` keeps one ledger for both, `x402-ledger.json` in the batch.
A wallet out of USDC, or a spent budget, stops the batch like a provider's
quota: the proxy's answer says `x402 wallet is out of USDC` (with the
address to fund) or `x402 budget spent`. The token still opens one route,
one model and one path; the wallet's secret never enters a trial, and the
key scan looks for it like any key.

```sh
python3 -I bench/harness/models.py wallet blockrun-claude-sonnet-5-5   # the address to fund
just preflight "blockrun-claude-sonnet-5-5 blockrun-glm-5-3"            # one paid call each (about $0.001)
MTX_X402_BUDGET_USD=200 just bench "blockrun-claude-sonnet-5-5 blockrun-gpt-6-1-sol" 5 3 0.13.0 1 0 high
```

What x402 changes in the numbers: the gateway quotes a call on its input
and its output ceiling, and x402 pays the quote, not the tokens the model
used. A call that names no `max_tokens` (Hermes names none) is quoted, and
capped, at 8,192 output tokens; set `max_tokens` on a model's table to give
it more room, at that price a call. Hermes's own token counts are kept as
for any route; what was paid is in `proxy.log`. Hermes's effort reaches the
gateway as OpenAI's `reasoning_effort`, as on any `chat` route without
`reasoning = "openrouter"`.

## 2. The model

One table per model in `bench/harness/models.toml`, by the name you'll
pass to `just bench`:

```toml
[kimi-k3]
api = "chat"
upstream = "https://openrouter.ai/api/v1"
reasoning = "openrouter"
model = "moonshotai/kimi-k3"
key = "OPENROUTER_API_KEY"

[llama-on-together]
api = "chat"
upstream = "https://api.together.xyz/v1"
model = "meta-llama/<model>"
key = "TOGETHER_API_KEY"
```

A name not in the file still works as before: `openai/<model>`, or a bare
name for Anthropic's.

## 3. Check it

```sh
just preflight "kimi-k3 gemini-3-1-pro"
```

One request of one token per model: it fails on a missing key, a refused
key or a model name the provider doesn't know, and prints nothing of the
key. `just bench` runs it for its Hermes models before the first trial
(not for `native:` models).

## 4. Run it

```sh
just bench "kimi-k3 glm-5-3" 5 3 0.12.0 1 0 high   # 5 trials per task, 3 at a time, high effort
just bench "inkling" 1 1 0.12.0 1 0 high
```

Arguments are positional: models, trials per task, trials at a time,
dataset version, time limit multiplier, `together` (1 runs the models at
once), effort. Our cross-family runs pass `high` explicitly; left empty,
no harness gets `--effort` and each runs at its own default (Hermes's is
medium), as releases up to now did. Results land in `jobs/bench/<batch>/`; read them with
`just review jobs/bench/<batch>`. A trial's `agent/` folder holds Hermes's
output (`hermes.txt`), its session (`hermes-session.jsonl`), the
trajectory (`trajectory.json`) and what Hermes's home held when the trial
started and ended (`hermes-home-start.txt`, empty, and
`hermes-home-end.txt`).

To run one task outside a batch, start the proxy yourself:

```sh
export MTX_PROXY_SECRET="$(python3 -I -c 'import secrets; print(secrets.token_hex(32))')"
python3 -I bench/harness/key_proxy.py --host "$(ip -4 -o addr show docker0 | awk '{print $4}' | cut -d/ -f1)" kimi-k3 > /tmp/proxy.url &
MTX_PROXY_TOKEN="$(python3 -I bench/harness/models.py token kimi-k3)" \
env -u OPENROUTER_API_KEY -u MTX_PROXY_SECRET PYTHONPATH=bench/harness harbor run -p bench/tasks/flash-crash-nvda -a mtx_hermes:Hermes \
  $(python3 -I bench/harness/models.py args kimi-k3 "$(cat /tmp/proxy.url)") --effort high --ak version=v0.23.1 -k 1 -n 1
```

The adapter refuses to run without the proxy (`--base-url` and
`--api-key-name MTX_PROXY_TOKEN`).

## What a batch cost

The key proxy reads each model call's usage out of its answer and appends
one line per call to `<batch>/usage.jsonl` (`usage_log.py`): the route, the
trial (the Hermes adapter points each trial at `<proxy>/<route>/t/<trial>`),
tokens, and the price when the provider reports one. Nous's inference API and
OpenRouter put it in `usage.cost`; Anthropic's and OpenAI's own APIs report
tokens only.

Once Harbor is done with a batch's runs, `just bench` runs
`finish_trials.py` with Harbor's Python: it writes each trial's tokens and
cost from that log into `result.json`'s `agent_result` (the original kept as
`result.json.orig`, the totals in `agent/usage.json`), and builds any
missing `agent/trajectory.json` from `agent/hermes-session.jsonl` with
Harbor's converter. Both used to be left to the agent adapter inside
Harbor's run, where they raced with it: Harbor calls the adapter's post-run
hook only when the trial's context is still empty, which its own token
counting during the run prevents. The session itself is kept by the
adapter in the container (`hermes_sessions.py`): Hermes exports only closed
sessions under a source filter, so every timeout and every long run used to
lose it. `bench/report.py` shows the mean cost per run by model and task and
each model's total, and warns of any trial with neither trajectory nor
session; the review page shows a model's cost per run.

Tested by `python3 -I bench/harness/test_usage_log.py` (a fake provider
behind a real proxy, and the finishing) and `test_hermes_sessions.py`.

## The harness check

```sh
just hermes-check flash-crash-nvda          # every route; or: just hermes-check flash-crash-nvda openai
```

First the proxy under attack (`proxy_attacks.py`): another route's
token, every other path (files, batches, fine-tuning, admin, traversal,
encodings, queries), another model, account headers, the machine's
network address, a key in an error body, the scan's encodings and
unreadable files, a stream cut mid-answer and a chunked body. Then two
trials per route (`openai`, `anthropic`, `openrouter`, `chat`), one
after the other, through the key proxy to a stand-in provider on the
machine (`bench/checks/hermes`), with no model and no real key: it checks
the install, the route, the tools offered, the effort as each API takes
it, the trajectory and token counts, that the second trial starts with
nothing the first planted (a skill, a memory, files), and that the
provider's key is in no trial file, including a copy of every process
environment the agent could read under `/proc` (which does hold the
route's token, as a control). It lists what Hermes asked the proxy for
beyond its model calls (all refused). Run it after bumping `hermes` or Harbor.

## Overlap model work and grading

On a worker with sufficient capacity, use six trial slots and three model slots
per job, with at most 24 graders across all jobs on that worker:

```sh
just bench "amazon-ergo gemini-neon" 5 6 17.0.0 1 1 "" 3 1 24
```

The final arguments are `effort`, `agents`, `cached`, and `grading_slots`.
`cached=1` also raises verifier RAM to 12 GiB. Keep the same `grading_slots`
across all jobs sharing a worker. This profile needs up to 96 logical CPUs for
verification plus headroom for agents. Reduce the grading limit on smaller hosts.
The cache is private under `~/.cache/mtx/verifier`. It retains full baseline
trajectories and refuses identity or evidence mismatches. Native-process anchors
still run fresh. See [the design](../../docs/DESIGN.md#benchmark-scheduling-and-baseline-reuse).

An already running batch can receive only the RAM adjustment, without restarting:

```sh
python3 -I bench/harness/verifier_resources.py jobs/bench/BATCH --hours 48
```

Scheduling and cache options apply to newly started jobs. Editing an active job's
configuration does not change its in-memory queue.
