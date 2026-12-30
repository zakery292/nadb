# What each planted fault gave

Four faults were built into nadb itself, one at a time, on a scratch copy
(`planted/*.patch`, `bin/plant.sh`), and lines of the set (`tests/planted.txt`) run five
times each against them and against the same copy without one (`none`):

- `early-answer`: a write is confirmed as soon as it is on the Peacekeeper's own
  disk, before a majority has it.
- `old-log-kept`: a node keeps entries of an older term in its log where the new
  Peacekeeper has others.
- `follower-reads`: at SERIALIZABLE a SELECT is answered by the data node the client
  is on, from what that one has applied, until its transaction writes.
- `no-proof`: a node that thinks it leads answers reads without proof that it does, as
  nadb did before the read lease.

"N of 5": so many of the runs were not valid. In brackets what found it, in how many of
them: the workload's checker, confirmed writes absent after the load or old at first, and
answers whose own word on who served them does not fit the others' (that alone would not
make a run invalid); then when, in the runs' histories, the first operation that shows it
had ended. "-": not tried. Five runs say roughly how likely a line is to notice such a
fault, not how likely it is exactly, and nothing about faults of other kinds.

nadb commit dc39c24, 29 December 2026, S: serializable:

| Line | none | early-answer | follower-reads | no-proof | old-log-kept |
|---|---|---|---|---|---|
| set-S-partition | 0 of 5 | **5 of 5** (the workload's checker 5, absent after the load 5, who served 1; first shown after 1.4 to 11.3 s) | - | - | **5 of 5** (the workload's checker 5, absent after the load 5; first shown after 9.7 to 23.1 s) |
| set-S-pause | 0 of 5 | - | - | 0 of 5 | **3 of 5** (the workload's checker 2, absent after the load 3; first shown after 6.7 to 60.6 s) |
| append-S-partition | 0 of 5 | **5 of 5** (the workload's checker 5, absent after the load 5; first shown after 1.5 to 28.5 s) | **5 of 5** (the workload's checker 5, old at first 5; first shown after 0.3 to 20.9 s) | - | - |
| append-S-pause | 0 of 5 | - | - | 0 of 5 | - |
| linear-S-partition | 0 of 5 | **5 of 5** (the workload's checker 5, absent after the load 5, who served 5; first shown after 1.3 to 1.7 s) | **5 of 5** (the workload's checker 5, old at first 5; first shown after 0.2 to 0.6 s) | - | 0 of 5 |
| linear-S-pause | 0 of 5 | - | **5 of 5** (the workload's checker 5, old at first 5; first shown after 0.2 to 8.4 s) | **2 of 5** (the workload's checker 2, old at first 2, who served 1; first shown after 19.2 to 22.1 s) | - |
| append-S-healthy | 0 of 5 | - | **5 of 5** (the workload's checker 5, old at first 5; first shown after 0.2 to 0.3 s) | - | - |
| linear-S-asleep | 0 of 5 | - | - | **5 of 5** (the workload's checker 5, old at first 5, who served 5; first shown after 17.2 to 36.9 s) | - |

Which line is there for which fault: `old-log-kept` shows in `set`, for the log holds
whole rows and a later write of the same row brings back what was missing. `no-proof`
shows seldom when the Peacekeeper is only frozen, because on waking it mostly hears from
its successor before it answers; so `asleep` was added, which wakes it cut off.

An earlier round (28 December, nadb commit 71686178, the first three faults, one run of
each line) gave the same picture but for one run: `linear` with partitions did notice
`old-log-kept` then, by two writes that were absent after the load. None of five here did.
