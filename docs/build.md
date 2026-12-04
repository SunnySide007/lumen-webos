# How the build runs

Lumen is built by one Claude session, **the builder**, with **lanes** that
write code beside it. The owner approved this way of working on 2026-10-31
and refined it on 2026-12-03, after the PC that held every brief, lane
report and rollback build died. The rules below are what a new builder, or
a builder on a new PC, needs to carry on. The live state is
[status.md](status.md); the plan of the day is the owner's.

## Who does what

* **The builder** is the project manager: one Claude Opus 5.5 session at
  extra-high effort (the owner's choice since 2026-10-31,
  [specs/depth.md](specs/depth.md#hand-off-of-2026-10-31)), working in the
  main checkout, because `.env`, `tools/out/` (the TV lock, the bench's last
  good build, the baseline) and `private/` exist only there.
  * It is the only one that touches the TV, merges, and edits
    `docs/status.md`, `docs/build.md` and `README.md`.
  * It reviews every pull request and reports to the owner.
* **A lane** is a background agent of the builder, one per milestone or
  part, named after it ("lane M4"), at the same model and effort, in a git
  worktree of its own.
  * It writes code and tests on a `claude/<topic>` branch made from a fresh
    `main`, pushes (the pre-push hook runs `make check`), opens one pull
    request and reports back.
  * It never touches the TV and never merges. Its questions go to the
    builder, not to the owner.
* **The owner** sees the builder and its pull requests, and is asked only
  what is theirs: tier C, keys, sittings and the product.

## Lanes

At most three run at once, and never two in one area:

| Area | Paths |
|---|---|
| shell | `shell/crates/lumen-shell`, `shell/crates/lumen-core`, `packaging/shell` |
| lumend | `shell/crates/lumend`, `shell/crates/lumend-proto`, `profiles/lumend` |
| Guard | `shell/crates/lumen-guard`, `profiles/privacy`, `profiles/guard`, `tools/guard*` |
| remote | `shell/crates/lumen-ctl`, `shell/crates/lumen-remote`, `shell/crates/lumen-remote-link`, `remote/`, `profiles/remote`, `tools/remote*` |
| bench, tools and CI | `tools/bench*`, `.github/`, `docker/`, `Makefile` |

A lane that has to reach into another area says so in its brief, and the
builder holds that area for it. On a `Cargo.lock` conflict, take `main`'s,
rebuild and check again.

### A lane's brief

Each brief holds:

1. the goal and its "done when", from the owner's plan;
2. the files the lane owns, the areas it may reach into, and the tests it
   adds;
3. its branch, `claude/<topic>`, made from a fresh `main`;
4. no TV: a worktree has no `.env`, and a lane never points one at the main
   checkout's;
5. no merging, and questions go to the builder;
6. what its pull request body must say (below).

### A lane's report is its pull request

The body says:

* what changed, and why;
* how it was tested (`make check`, the new tests, a simulator screenshot
  for the shell);
* what was not verified;
* every TV step the builder is to run, each with its tier
  ([safety.md](safety.md#working-without-asking-from-2026-11-08)) and its
  undo.

## Merging

* The builder reviews every pull request with a reviewer that reads the
  code, not the lane's summary. lumend's and Guard's root code (M5, M7) also
  gets a security review, and merges only with nothing CRITICAL or HIGH.
* One merge at a time, once CI is green on a head that contains the latest
  `main`:
  * `gh pr merge --merge --delete-branch`, with the subject
    `Merge claude/<topic> at <sha>: <what>`;
  * then the lane's worktree and its `lumen-target-*` Docker volume go.
* CI runs on every pull request and on `main`, and keeps each `main`
  build's IPK and TV binaries as artifacts.

## The TV

* Only the builder touches it, from the main checkout, through `tools/*.sh`,
  never raw `ssh`. A TV job outside `tools/bench.sh` runs under
  `tools/bench.sh with-lock`.
* [safety.md](safety.md) exactly as written: tiers A, B and C; in the night
  window (00:00 to 06:00 TV time) only work that lights nothing on the
  panel; idle windows and the weekday slot for anything that puts Lumen in
  front; a real remote press makes a run yield; a backup before every tier B
  change; the kill switch.
* The TV measures the IPK CI built from a commit, or a local `make ipk` with
  its commit recorded. `last-good` and `baseline.json` move only after a
  passing gate.

## Notes and durability

* Nothing that shows what the household uses goes into git: the repository
  is public. Guard's reports stay in `private/guard/`.
* After each merge the builder writes its notes (lanes in flight, pull
  requests, waits, decisions) to `tools/out/sessions/builder.md`, so a new
  session or PC picks up from there.
* After each milestone the builder reminds the owner to export
  (`tools/handoff.sh export`, [setup.md, section
  6](setup.md#6-another-pc-or-one-that-died)), which carries `tools/out/`,
  the notes included, off the PC.

## Reports

After each milestone and at least weekly
([safety.md, "Reports"](safety.md#working-without-asking-from-2026-11-08)):
the pull requests, TV numbers with the model and firmware, every tier B
change with its undo, tier C asks, and exactly what waits on the owner.
Questions for the owner come batched, each with a recommended default.

## On Windows

* Git may run with `core.fileMode=false`, so a new script is committed
  100644 unless `git update-index --chmod=+x` marks it; CI runs the tools
  directly and bats then fails with "Permission denied".
* `python` may find the Microsoft Store's placeholder. Tools that need
  Python take it from `PYTHON` (or `LUMEN_PYTHON` for `guard.sh`).
* Lane worktrees live in `.claude/worktrees/`, which git ignores.
