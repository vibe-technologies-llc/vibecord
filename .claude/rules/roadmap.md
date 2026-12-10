# Roadmap

`docs/ROADMAP.md` is the index of open work and states the entry format: one entry per piece of
work in one of the files its table lists (`VERIFICATION.md`, `BUGS.md`, `FEATURES.md`,
`PERFORMANCE.md`, `QUALITY.md`), each opening with a size bracket (`[S]`, `[M: blocked decision]`,
`[L: blocked <title>]`) and ending in **Done when**.

- A finished entry is deleted in the commit that finishes it, never ticked. What it established
  goes into `CLAUDE.md`, a rules file or the code first; a part still open stays as a rewritten
  entry. An entry that names another in `blocked <title>` is unblocked in the same commit.
- Code that passes the tests but has not run against the real Phoenix is not done: its entry moves
  to `VERIFICATION.md`, rewritten as the live check that is left.
- Work found along the way is filed in the same commit, in the file of its kind; a new kind gets a
  new file and a row in the index, and an emptied file is deleted with its row.
- `blocked decision` entries are for the user to rule on; put them with a recommendation rather
  than picking one.
