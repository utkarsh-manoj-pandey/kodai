# KodaiBench-mini Results (`mock`)

- **Passed:** 0/10 (0.0%)
- **Total wall time:** 10746 ms
- **Peak RSS:** 8 MiB

| ID | Lang | Title | Pass | Agent OK | Steps | Wall (ms) | RSS (MiB) | Detail |
|---|---|---|---|---|---|---|---|---|
| T01 | python | Fix off-by-one in paginate() | no | yes | 2 | 2331 | 7 | mock harness dry-run; FFF                                                                      [100%] |
| T02 | python | Add --verbose flag to CLI | no | yes | 2 | 1135 | 8 | mock harness dry-run; .F                                                                       [100%] |
| T03 | python | Rename calc_tax to compute_tax across 4 files | no | yes | 2 | 39 | 8 | mock harness dry-run; Found leftover calc_tax in tax.py |
| T04 | rust | Fix borrow-checker error in merge_maps | no | yes | 2 | 106 | 8 | mock harness dry-run; error[E0502]: cannot borrow `*base` as mutable because it is also borrowed as immutable |
| T05 | rust | Implement Display for Money | no | yes | 2 | 207 | 8 | mock harness dry-run; running 1 test |
| T06 | rust | Add error variant and propagate with ? | no | yes | 2 | 143 | 8 | mock harness dry-run; error[E0599]: no variant, associated function, or constant named `NegativeValue` found for enum `ParseError` in the current scope |
| T07 | typescript | Fix missing await in async workflow | no | yes | 2 | 407 | 8 | mock harness dry-run; ✖ loadGreeting awaits fetchName (1.627517ms) |
| T08 | typescript | Add input validation to createUser | no | yes | 2 | 229 | 8 | mock harness dry-run; ✖ rejects blank name (1.387497ms) |
| T09 | javascript | Convert callback API to Promise | no | yes | 2 | 214 | 8 | mock harness dry-run; ✖ readValue returns a Promise (1.645631ms) |
| T10 | go | Add context cancellation to worker loop | no | yes | 2 | 5912 | 8 | mock harness dry-run; --- FAIL: TestRunWorkerCancels (0.50s) |
