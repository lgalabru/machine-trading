# Machine trading on Prime

This package exposes the public mtx benchmark as a Verifiers v1 taskset.
It loads Harbor revision 16, release `0.14.0`, by content digest. Task images,
instructions, artifacts and grading remain in that published dataset.
From package `0.14.0`, the package version follows the benchmark release.
The earlier Prime package `0.1.0` points to Harbor `17.0.0`; it remains a
separate release and does not represent benchmark `0.14.0`.

The default taskset contains all seven tasks. For an integration pilot, select
`flash-crash-spcx` using `env.taskset.tasks` and one rollout.
Use the Prime runtime for hosted execution or Docker for self-managed execution.
Keep the upstream timeouts, resource requests and separate verifier enabled.
The taskset rejects overrides that disable its isolation or time limits.

The evaluator must supply `MTX_EVAL_SEED` as a secret. Harbor resolves it only
for verification. Never place the seed in task data, package files, agent
environment variables or a public evaluation configuration. Reuse a seed only
when deliberately comparing runs on identical sessions.

Hosted execution needs a published Hub package and sandbox access. No training
job or persistent volume is required. Model inference, child sandboxes and trace
storage can incur charges; approve a concrete run configuration before dispatch.

This adapter has not yet established score or sandbox parity with Harbor.
Treat initial runs as integration checks, not official benchmark results.

Validate the package without starting a sandbox:

```sh
uv run --project bench/prime python -m unittest discover -s bench/prime/tests
```

The checks download the pinned public tasks and inspect isolation, secrets,
images and deadlines. They do not execute an agent or verifier.
