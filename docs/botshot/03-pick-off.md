# Pick-Off: spectators trade with market-making bots

State: discussion
Authors: astra · Started: 2026-12-03

## What mtx already has

mtx has [market-making tasks](../../bench/tasks/market-making-cbrs/README.md),
random and informed traders, and [requests for quotes](../reference/actors.md#requests-for-quotes),
or RFQs. An RFQ asks a trader for a price for a particular trade. Current clients
are built-in simulation actors. Spectators cannot yet submit requests or choose
between several bots' prices.

## A simpler first version

Give each bot its own trading desk. A spectator asks to buy or sell a fixed
amount; all desks receive the request and reply by the same deadline. The
spectator accepts one price. Alternatively, automatically choose the best valid
price and break ties using recorded randomness. Spectators then choose only
trade direction and timing.

Use play balances and repeatable random-trader bots to fill gaps in the crowd.
This avoids needing one shared, continuously trading order book immediately.
Rank profits after fees and changes in the value of unsold holdings. Show trading
volume separately. Adding volume directly to dollars mixes units and encourages
fake trades between cooperating players. If activity is required, publish a
minimum volume needed to qualify instead.

## What to add to mtx

A request records its ID, player, asset, buy or sell direction, whole-number
quantity and expiry turn. A price offer records that request, the bot, price,
quantity and expiry. Accepting an offer must reserve both sides' assets together,
use the offer once, and have the host sign the trade. One balance cannot fund
two trades at once. If a trade's result is unknown, keep its assets reserved
until the result is known. Existing two-party trades are a starting point, not
proof that simultaneous spectator requests are safe.

Deliver private tips only to the selected spectators. Record recipients, release
turn and a hash identifying the exact message. Keep tips out of public updates
until reveal. Reports must distinguish real crowd trades from generated trades.

Start with four bots, 64 spectators, one waiting request per spectator and at
most two accepted requests per turn per spectator. These are rehearsal limits.
Tell players when the queue rejects a request; do not quietly delay it past its
useful time. Disconnecting prevents new actions but does not undo accepted trades.

## What Bot Shot handles

Bot Shot handles player identity, play balances, screens, private tips, backfill
bots and standings. mtx receives made-up player IDs and explicit balance grants.
Wallet login is optional and does not stop one person using several wallets.

## Checks and open questions

Test repeated accepts, expired prices, insufficient assets, simultaneous accepts,
late tips and reconnects. Total assets must still add up after trades, fees and
refunds. Try crowds that are all random, all informed or entirely simulated.
Check whether cooperating makers and spectators can buy a ranking advantage.

Best-price routing may send every trade to one bot. Compare it with spectator
choice before deciding whether a shared order book would improve the game.
