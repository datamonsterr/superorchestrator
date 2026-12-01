# CI continue summaries

Rules-based extraction condenses failed GitHub Actions job logs into a short, bounded failure summary before sending a continue message to the subagent.

## Token size

Estimated at `ceil(chars / 4)` tokens, comparing raw `--log-failed` output against `FailureSummary::render(1500)`:

| Fixture | Raw chars | Raw tokens | Summary chars | Summary tokens | Reduction |
| --- | ---: | ---: | ---: | ---: | ---: |
| node-web-size-real.log | 87408 | 21852 | 103 | 26 | 99.9% |
| rust-compile.log | 2282 | 571 | 180 | 45 | 92.1% |
| rust-test.log | 2848 | 712 | 293 | 74 | 89.6% |
| node-tsc.log | 1050 | 263 | 268 | 67 | 74.5% |
| node-vitest.log | 1247 | 312 | 193 | 49 | 84.3% |
| python-pytest.log | 1601 | 401 | 169 | 43 | 89.3% |
| go-test.log | 801 | 201 | 138 | 35 | 82.6% |
