# Status

The live status of Lumen, kept by the builder session. History, and the
reasoning behind the order, are in [specs/depth.md](specs/depth.md) and
[roadmap.md](roadmap.md). The plan of 2026-11-08 (approved by the owner):
stages 0 to 5 below. How TV work runs without asking: [safety.md, "Working
without asking"](safety.md#working-without-asking-from-2026-11-08).

Every speed number cites the TV: an LG OLED55B9PUA, webOS 4.10.2-31,
firmware 05.50.00, unless it says otherwise.

"Merged" below means reviewed and passing `make check` on the PC. A part
is **done** only once it has run on the TV; the "On the TV" column says
which.

## Now (2026-11-10)

| Stage | State | On the TV |
|---|---|---|
| 0. Rules | **Done** (324de1a). Night window 00:00 to 06:00 TV time with a dark screen; daytime idle windows; from 2026-11-10 the owner's weekday slot, 10:00 to 15:00, in which an HDMI input in front is no bar. | In force |
| 1. Fix and measure | **Done** (2026-11-08). Baselines in [device/bench.md, "Measured"](device/bench.md#measured). | Measured |
| 2. Speed | **The Home press meets its target.** `lumend` keeps the shell hidden on the Wayland path from boot and after a close; a Home press then shows Lumen 194 to 229 ms after the key goes down with a 180 ms hold, which is 14 to 49 ms after its release (LG acts on the release), against 843 to 864 ms with the shell closed. `tools/tv.sh close` and `install` hold the keeper for two minutes. Left: the lean track, lifecycle version 2, and starting the shell sooner than 157 s after a boot. | `lumend` with six parts (`s1`, `senders` acr2, `lg-home`, `icons`, `modes`, `shell`), rebooted twice |
| 3. Design | **The new home and the six design notes are merged** (9ef55e1 and a1d9a58, at 90a3880) past the gate with all 30 icons: home 17.04 ms, Pages 17.14 ms, Control Center 16.98 ms. The owner's first test with the real remote (2026-11-10): the pointer must select the tile under it; a click opened the focused tile. The fix, 57c4831, is merged (fd3d44e) past the gate with all 30 icons (home 17.02 ms, Pages 17.12 ms, Control Center 16.50 ms) and after the owner's own test ("Pointer is right"). The stutter on coming back in front has a bench pattern (`tools/bench.sh front`) and a baseline: 8 vsyncs skipped in the 0.7 s fade, slow frames of up to 74 ms, all submit time. The fix is merged at a433623: the fade waits for the window's focus and the gradient under it is a fill, which leaves 2 vsyncs skipped and at most one slow frame; the art shows 136 to 263 ms later for it. | a433623 installed as the Home and the bench's last good |
| 4. Privacy | Guard **G3's build runs in log mode**, in clear, from its own boot hook. Tried on the TV: default deny (`block trial`) with the live store-safe check and Netflix, YouTube and Plex launching; the learning window; Quad9 over TLS (`tls trial`), its fallback when port 853 is refused and its return; the clock fallback. Blocking for the family, and TLS for good, are the owner's tier C yes. | G3 binary and hook, log mode |
| 5. Finish | **R3 is done** (the owner's sitting of 2026-11-11): the Windows app saved the TV, opened its link, and every row passed, with 47 requests answered in the TV's log. The pad was hidden until the TV got the current `lumen-ctl` with `keys inject`; a key takes 60 ms. Not tried: turning the TV on by Wake-on-LAN. R4 is merged and not verified: the phone service started and its certificate checked from the PC, then the owner put the phone off, so it is stopped with no phone paired. **The richer remote is merged** (6bd7825, the owner's ask): a thin remote at the side of the desktop, a touchpad, volume and channel rockers, shortcuts, and number, colour, Info and Exit keys. The owner tried the thin remote against the B9 ("buttons work", "Looks right"). The new keys were pressed on the TV the same day and each reached the shell ([bench.md, "Codes"](device/bench.md)). Menu is the gear, code 139, learned from the owner's presses under `watch-remote`; the owner saw it open LG's settings panel. A true pointer for the touchpad (`pointer.move`, `pointer.click`) is built and passes on the PC; it is not on the TV and not tried there. | `lumen-ctl` 4643efca with `keys inject` and the new key names; the phone service's files, stopped, no 8443 rule |

## On the TV

* **Installed:** a433623 (the pointer and the smooth fade back in front;
  main has the same shell code), as the Home and the bench's last good.
  The builds before it (57c4831, f5419d9) and the old home (3a89955) were
  kept in `tools/out/` on the old PC, and went with it; git has their
  commits.
  A Home press shows the shell
  lumend keeps hidden, on the Wayland path; a launch by a tool or after a
  bench is on SDL until the shell next closes.
* **Hooks** in `/var/lib/webosbrew/init.d`: `lumen-guard` (G3) and `lumend`
  (the door). `lumen-privacy` and `lumen-home` are retired to
  `/var/lib/lumen/lumend/retired/`; `tools/lumend.sh door remove` puts
  them back. `lumen-ctl` behind its forced key and route D are as before.
* **Remote:** `lumen-ctl` 4643efca with `keys inject` since 2026-11-11
  (the builds before it are kept beside it as `lumen-ctl.before-menu`,
  `lumen-ctl.before-rich` and `lumen-ctl.before-20261111`;
  `tools/remote.sh config keys=none` hides the pad). `lumen-remote` and the
  phone page are copied but not running, with no 8443 rule.
* **Not on it:** a running `lumen-remote`; Guard blocking; TLS.

## The PC (2026-12-04)

The PC that built everything above died on 2026-12-03, and a new one,
Argon, took over the same day. The TV takes Argon's key since 23:30 PT:
the owner turned Telnet on in Homebrew Channel, `tools/handoff.sh rekey`
added the key, and Telnet is off again ([setup.md, section
6](setup.md#6-another-pc-or-one-that-died)). Lost with the old PC: `.env`,
Guard's owner rules, the backups, the bench's last good builds, the old
home's restore archive, and Lumen Remote's key, CA and Windows app. The TV
holds the owner rules (`tools/guard.sh owner pull`) and the installed build
(`tools/bench.sh last-good a433623`); the rest is made again. The dead
PC's two keys still open the TV until they are retired: its root key
(`lumen-tv`) with `tools/handoff.sh forget`, and Lumen Remote's
forced-command key (`lumen-remote`) with `tools/remote.sh remove`, which
takes `lumen-ctl` with it until M8 puts it back. From now on
`tools/handoff.sh export` keeps what lives outside git in one encrypted
file, and the build runs as [build.md](build.md) says.

## The plan of 2026-12-03

The owner approved milestones M0 to M9 on 2026-12-03: this PC set up (M0),
CI on `main` with the TV build kept (M1), the hand-off kit (M2), Guard's
decision (M3), Wayland for every launch and a faster boot (M4), icons and
the Privacy read through `lumend` (M5), retiring what `lumend` replaced
(M6), Guard's hook in Rust (M7), the pointer on the TV (M8), and new TV
work in Rust (M9).

| Milestone | State |
|---|---|
| M0. This PC | **Done** (2026-12-03): Docker, PowerShell 7, Python 3.13, its own TV key |
| M1. CI and tests | **Done** (6aad5a4, 2026-12-04): CI on every pull request and on `main`, each `main` build's IPK and TV binaries kept as an artifact (`lumen-tv-<commit>`, 90 days); the container on Ubuntu 26.04, with the test fixtures that broke on it fixed |
| M2. Hand-off kit | In review: `tools/handoff.sh` (check, add, rekey, keys, forget, export, import), setup.md section 6, and how the build runs ([build.md](build.md)) |
| M3 to M9 | To do |

## Next

1. The owner's eye on the fade back in front: it is smooth now, and
   the art shows about 0.2 s later. Wayland for
   every launch (the IPK's `platform` file) once the pointer works. A
   build installed over one that carried the icon copy shows 4 of 30
   icons until `lumend` next starts: the first copy needs an owner.
2. Guard's log-mode preview over days of the family's use (G2 step 5),
   then the owner's two tier C questions with the results.
3. The touchpad's pointer tried on the TV (a new `lumen-ctl`, then a drag
   and a click with the owner watching), then R4's phone rows at a second
   sitting, the TV lock held throughout.
4. The lean track from the survey: apps left running behind Lumen hold far
   more memory than any LG job (Prime Video's 134 MB, Netflix and YouTube
   246 MB together), so the first candidate is closing them, not stopping
   jobs.
