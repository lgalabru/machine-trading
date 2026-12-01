# Public infrastructure

mtx is public infrastructure and a public good. Implement reusable wallet
checks, transaction construction, transport, confirmation, accounting,
mandate enforcement and benchmark tooling here. Keep the interfaces useful
to operators other than the one requesting a change.

Production strategy selection, learned signals, proprietary bidding
policies, capital allocations, wallet identities and deployment evidence
belong to the operator's private repository. Do not copy those into mtx,
its tests, documentation, issues or pull requests. Use synthetic identities
and explicit caller-supplied requirements in reusable examples and tests.

Public benchmark reference strategies, benchmark results and protocol
fixtures are intentional parts of mtx. Preserve that distinction when
moving a capability out of a private application.
