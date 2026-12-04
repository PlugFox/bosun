# Dashboard read replay

The jsdom fixture opens Board, types a search during the initial request, loads the second
Ready page, opens Progress for a synthetic repository, opens Usage and Run analysis, and
returns to Board with revised rows. It adds a second overlapping consumer to selected RPCs.
The baseline uses separate connection objects with identical fixture credentials and typed
requests for those consumers. The coalesced run uses one connection object.

| Step | Successful reads, baseline | Successful reads, coalesced | Render time from start |
| --- | ---: | ---: | ---: |
| Board search | 8 | 7 | 150 ms |
| Load the next Ready page | 2 | 1 | 270 ms |
| Progress | 5 | 4 | 510 ms |
| Usage | 4 | 3 | 630 ms |
| Run analysis | 2 | 1 | 750 ms |
| Return to Board | 10 | 8 | 990 ms |
| **Total** | **31** | **24** | **990 ms** |

Each successful fixture RPC took 120 ms on the virtual clock in both runs. The counts omit
aborted requests. Both runs produced the same render checkpoints and card order. The fixture
checks input focus and the compact and wide board controls while responses are pending. The
counts and timings describe this scripted overlap and delay in jsdom.

Run from the repository root to replay and print the measurements.

```sh
cargo xtask web
npm --prefix target/web test -- --disableConsoleIntercept -t "replays delayed Board"
```
