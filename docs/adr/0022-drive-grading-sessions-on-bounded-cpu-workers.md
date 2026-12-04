# ADR 0022: Drive grading sessions on bounded CPU workers

Status: accepted (2026-12-03)

## Context

The grader used `buffer_unordered` to poll several session futures in one
parent task. This overlapped I/O but serialized CPU work inside their polls.
Increasing container memory admitted more sessions without making that work
parallel. The benchmark hosts had idle CPU capacity while graders timed out.

## Decision

We drive each admitted session on Tokio's existing blocking thread pool.
The async runtime remains available for RPC and timers. Admission retains the
existing memory, user and `--jobs` limits. Workers own their inputs, retain
scenario indices and key derivation, and are cancelled and joined on early
termination. We add no scheduler dependency.

See [Benchmark scheduling and baseline reuse](../DESIGN.md#benchmark-scheduling-and-baseline-reuse).

## Consequences

CPU work can use the cores already assigned to the verifier. Per-session
worlds and reports remain independent of completion order. A grade owns a
bounded number of worker threads in addition to its async runtime threads.
Cancellation is cooperative between future polls, so stuck cleanup fails the
grade after two minutes. Performance validation must compare scores and full
session reports, excluding only wall time, against the published grader.

## Validation

A release-mode comparison against the published release 17 grader uses four
CPUs, 12 GiB and four drawn scenarios per task. Both public anchors and the
candidate run on the same synthetic seed. Market making takes 781 seconds
instead of 923. All 53 rewards and 12 session trajectories agree after
excluding `wall_ms` and `turn_ms`, which measure elapsed wall-clock time.
The grader unit suite passes 660 tests, and Clippy passes with warnings denied.
