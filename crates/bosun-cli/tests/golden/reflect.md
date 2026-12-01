# bosun reflect: personal

Range: 2000-01-10T00:00:00Z to 2000-01-11T00:00:00Z (end excluded).

## a (claude)

Items 2, attempts 3, timed attempts 3, wall time 0:22:11, parked 0:15:00.

**Where the time went**

| step | share | total | median per attempt | p90 per attempt | slowest attempt | git processes |
| --- | ---: | ---: | ---: | ---: | --- | ---: |
| session | 29.9% | 0:06:38 | 0:01:40 | 0:03:19 | local:demo#1 attempt 1 (0:03:19) | 0 |
| verdict | 2.9% | 0:00:38 | 0:00:19 | 0:00:19 | local:demo#1 attempt 1 (0:00:19) | 6 |
| landing | 0.8% | 0:00:10 | 0:00:10 | 0:00:10 | local:demo#1 attempt 2 (0:00:10) | 4 |
| claim | 0.2% | 0:00:02 | 0:00:01 | 0:00:01 | local:demo#1 attempt 1 (0:00:01) | 10 |
| other | 66.3% | 0:14:43 |  |  |  |  |

inside the steps above

| step | total | median per attempt | p90 per attempt | slowest attempt | git processes |
| --- | ---: | ---: | ---: | --- | ---: |
| base verdict | 0:00:00 | 0:00:00 | 0:00:00 | local:demo#1 attempt 1 (0:00:00) | 2 |

**Inside the sessions**

Model 0:06:33 (98.7%), tools 0:00:05 (1.3%), subagents 0:00:06 (1.5%).

| command | calls | total | share of session | p90 |
| --- | ---: | ---: | ---: | ---: |
| `Bash cargo` | 1 | 0:00:05 | 1.3% | 0:00:05 |

**Where the tokens went**

| category | eqv | share |
| --- | ---: | ---: |
| output | 1470 | 44.8% |
| cache_write | 1225 | 37.3% |
| cache_read | 490 | 14.9% |
| input | 98 | 3.0% |

Cache-read share of the prompt 90.1%, eqv per attempt (median) 1139, eqv per commit 820.

**Slowest attempts**

| item | attempt | wall time | session time | verdict time | eqv |
| --- | ---: | ---: | ---: | ---: | ---: |
| local:demo#1 | 2 | 0:16:50 | 0:01:40 | 0:00:19 | 653 |
| local:demo#1 | 1 | 0:03:40 | 0:03:19 | 0:00:19 | 1490 |
| local:demo#2 | 1 | 0:01:41 | 0:01:39 | 0:00:00 | 1139 |

