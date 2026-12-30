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
