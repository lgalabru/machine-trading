# Test fixtures

`details/bot/*.json.gz` are session detail files written by the grader's
own `write_details` (2026-12-13), as `mtx grade --details` writes them:
`calm` (120 steps, made $12.50 against the reference's $20) and `crash`
(3 steps, a refused `requestAirdrop`, so disqualified). They pin the format
the bot tools read: a change to the grader's detail format that breaks
`StoredSession::read` fails these tests. Regenerate them the same way if
the format changes on purpose.

The practice scenarios come from `bench/tasks/weekend-gap-spcx`, read in
place, so the tests follow the real format.
