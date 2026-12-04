# LG's icons through a root copy

The shell runs as an ordinary webOS app in a jail. The jail mounts
`/media/developer` but not `/usr/palm/applications`, `/media/cryptofs/apps`,
`/mnt/otncabi` or `/usr/palm/plugins/inputapps` (its `/proc/mounts`,
OLED55B9PUA, firmware 05.50.00, 2026-10-21). So only developer-mode apps'
icons resolve: 4 of the 30 tiles on the B9 (shell-mvp.md, B3). The other 26
show their letter.

This spec gives those 26 tiles their icons. Root copies LG's app and input
icons into Lumen's own app folder, which the jail can read. The owner allowed
a root copy on 2026-10-22 (`docs/specs/look-and-feel.md`, owner's decision
2: "LG's app icons copied through Homebrew Channel's exec, reversible, with
every TV step asked first") and approved this track at Gate 1 for the four
side sessions.

## Who copies: lumend, not a script

The copy was first a script in the IPK, `lumen-icons.sh`, which the shell
had Homebrew Channel's `exec` run as root; the Privacy panel's read was a
second one beside it. Both sat in Lumen's folder under `/media/developer`,
which LG's developer mode makes 0777 at every boot (b9.md, "Platform"): root
ran a file anyone could rewrite. Since M5 the copy is `lumend`'s `icons`
part, root's own daemon (decision 14), whose binary is in
`/var/lib/lumen/lumend`, a folder only root can change. Root runs nothing
from `/media/developer` and nothing from the IPK, and the shell asks over
`lumend`'s socket, which takes no path, command or file name. The scripts,
their bats tests and the shell's `exec` calls are gone.

## The design

### Where the copy goes

`/media/developer/apps/usr/palm/applications/io.github.sunnyside007.lumen.shell/lg-icons/`,
inside Lumen's own app folder:

* the jail mounts `/media/developer`, so the shell reads it at the same path;
* docs/safety.md, rule 1 lets Lumen write in its app directories;
* uninstalling the app removes the folder, and with it the copy. So does
  installing a new IPK over the old one: an install leaves 4 of 30 icons
  (two runs on 2026-11-10) until the next copy.

The copy mirrors each icon's absolute path: LG's
`/media/cryptofs/apps/usr/palm/applications/netflix/LARGE_APP_ICON.png` is
copied to `lg-icons/media/cryptofs/apps/usr/palm/applications/netflix/LARGE_APP_ICON.png`.
So the shell finds a copy from the path luna gives, with no table. Every
folder name in the copy is either one of the fixed roots below, a validated
app ID, or a validated part of a path.

Next to it, while a copy is going, are `lg-icons.new/` (the copy being
made) and `lg-icons.old/` (the one it replaces, for a moment). A copy
removes them when it ends. The copy's lock is not here but in `lumend`'s
own folder (step 2). An `lg-icons.lock` here is the old script's, which a
build from before M5 still runs; `lumend` only reads it.

### What a copy does

`shell/crates/lumend/src/icons.rs`, every check the script made, in the
same order:

1. **Refuses** unless the folders our installs set are sane: the three
   shared ones, `/media/developer/apps/usr`, `usr/palm` and
   `usr/palm/applications`, and Lumen's own. Each must be a real folder (not
   a link), root's and writable by no one else, or a non-root writer could
   swap one and steer root's writes. Their modes come from the folder modes
   in the data.tar of the last IPK installed, which `tools/ipk/fix_modes.py`
   makes 0755. `/media/developer` and `/media/developer/apps` are not
   checked: LG's developer mode makes them 0777 and no IPK sets them ("Known
   limits"). The walk to Lumen's folder is one name at a time with no link
   followed, and the folder is held open from then on: every write is
   relative to it.
2. **Locks** with an `flock` on `/var/lib/lumen/lumend/icons.lock`, a
   plain file of root's in a folder only root can reach, as the daemon's
   own lock is. So the daemon and a `lumend icons` never copy at once, the
   kernel lets the lock go with its holder however that ended, and nothing
   in Lumen's folder can hold or wedge it. The lock file is made new, or
   used only if what is opened, never through a link, is a plain file of
   root's with one name. A copy that finds it held answers `busy`. So does
   one that finds the old script copying: its `lg-icons.lock` links to the
   PID of a live process run by root (real and effective uid, from its
   `status`) whose command line names `lumen-icons.sh`; another uid's
   process at a PID a killed script left holds nothing. (The script does
   not see `lumend`'s lock, so while a build from before M5 runs, the two
   can still overlap.)
3. **Puts back** a copy that one cut off mid-swap left as `lg-icons.old`.
4. **Asks luna** itself, as root, for `listLaunchPoints`. A reply over
   4 MB, or without `"returnValue":true`, fails the copy and leaves the one
   there was.
5. **Plans the apps' icons.** It takes every `"icon"` and `"largeIcon"`
   string out of the reply, and keeps a path only if all of these hold:
   * it ends in `.png` or `.PNG`, has only `A–Z a–z 0–9 . _ / -`, no empty,
     `.` or `..` part, and is at most 255 bytes past the app's folder;
   * it starts with one of four fixed roots, the folders `listApps` gives
     LG's and the store's apps on the B9: `/usr/palm/applications`,
     `/media/cryptofs/apps/usr/palm/applications`,
     `/media/system/apps/usr/palm/applications` and
     `/mnt/otncabi/usr/palm/applications`. `/media/developer` is left out:
     the jail reads those apps directly, and they are the easiest to plant;
   * the next part, the app's folder, is a valid app ID: `A–Z a–z 0–9 . _ -`,
     not starting with a dot, at most 255 bytes;
   * no link leads out of the app's folder on the way to it, and it is a
     regular file.

   At most 128 app icons are planned; paths that fail a check do not count
   against that.

   LG Home's icon is planned with them. No launch point names it (its
   appinfo says `visible: false`), but the shell shows LG Home as a tile of
   its own, the way back to it with Lumen as the TV's Home
   (takeover/README.md). So the copy adds one fixed path,
   `/usr/palm/applications/com.webos.app.home/assets/icon.png`, where
   `listApps` puts it on the B9 (its `folderPath` and its `icon`), if
   anything is at that path, and checks it like the others. A launch point
   that names it too gives one copy.
6. **Plans the input icons:** each regular `.png` in
   `/usr/palm/plugins/inputapps/assets/small`, LG's own folder on the
   read-only system image (where `getAllInputStatus` points every input on
   the B9), with the same checks, at most 64.
7. **Skips** the work if nothing changed: a sum of `lumend`'s version, the
   plan, and each planned file's size and times is kept in `lg-icons/.sum`
   (not a secure hash: it only notices change).
   The same sum answers `unchanged`. So an app added or removed, an icon
   replaced where it was, or a new `lumend` redoes the copy.
8. **Copies** each planned file: it reads it once, at most 1 MB + 1 byte,
   opened without following a link or waiting on a pipe, and keeps it only
   if it is at most 1 MB (the shell's own limit, `lumen-shell`'s
   `icons.rs`), starts with the 8-byte PNG signature, and the copy stays
   within 8 MB in all. Checking the bytes it copied, not the file it opened,
   means a file swapped after the plan still cannot put anything but a small
   PNG into Lumen's folder. (The script's `head` could hang on a pipe
   swapped in; this cannot.)
9. **Swaps** the new copy in once it is on disk: `lg-icons` becomes
   `lg-icons.old`, `lg-icons.new` becomes `lg-icons`, and `lg-icons.old` is
   removed. A tile that asks for its icon in that moment shows its letter.
   A copy cut off between the two renames keeps `lg-icons.old`, which the
   next one puts back (step 3).
10. **Reports** `changed, <n> copied, <m> refused`, the same line in
    `lg-icons/status` as the script wrote (`lumen-icons: changed, …`), and
    in `lumend`'s log.

Files are 0644 and folders 0755, owned by root: the shell reads them, and
only root writes them.

### What starts a copy

Only with the `icons` part on in `lumend.conf` and the kill switch off.

1. **The bus coming up** (`bus_up`): once per `lumend` start.
2. **The file-mode walk** (the `modes` part), when it finds no copy: no
   `lg-icons/` and no `lg-icons.old/`. An install takes the copy away and
   wakes the walk, so the copy comes back without anyone asking. The walk's
   copies are paced: at least 10 s apart; while they fail, the next waits
   60 s, then twice as long each time, up to 30 min; a copy made, or one
   found, starts the count again. One that finds the lock held (`busy`) is
   no failure: the walk looks again 10 s after it started. A walk while a
   copy is under way looks again when it ends.
3. **The shell's ask**, `icons` over `lumend`'s socket, after its first
   list (below). An ask during a copy waits for it, and more than four
   waiting are refused with `error too-fast`. An ask within 30 s of a copy
   that worked gets `icons recent`, but only while Lumen's folder still
   holds the copy; after one an install took away, it starts a copy. An
   ask within 30 s of a copy that failed hears that failure again and
   starts none, so asks can't make failing copies (a thread, a luna call,
   a log line and a status rewrite each) every few seconds.
4. **By hand**, `lumend icons` as root: a copy now, beside the daemon or
   without it. It waits up to 90 s for a copy under way, prints the answer,
   and exits 0 only for `changed` or `unchanged`. The bench runs it after
   each install (`tools/bench.sh`, `settle_install`).

Every copy is one at a time (the lock), and no two start within 5 s of each
other, whatever came of the first: an ask inside those 5 s hears the last
answer again, so one that keeps finding the lock held starts nothing. If
that answer was `changed` or `unchanged` but the copy has gone since (an
install took it), the ask hears `busy` instead, so the shell asks again
and that ask copies. A copy nobody asks for that the pace or a copy under
way holds off (the bus's, or the one after the walk fixes the folders'
modes) is kept, and starts once they allow. The answers are
`changed <n> <m>`, `unchanged`, `busy`, `recent`, `failed <fault>` and
`off` (`lumend-proto`). A copy goes to `lumend`'s status file and log, a
busy one to the log only.

When a copy the shell did not ask for (the walk's, the bus's) changes
Lumen's folder, `lumend` tells the shell unasked, `icons changed <n> <m>`,
over the connection that said `hello`. When the walk finds a copy that
`lumend` did not make where it last found none (a `lumend icons` by
hand), it tells the shell `icons recent` the same way. Either way the
shell lists again.

### How the shell asks, and lists again

`lumen-shell/src/lumend.rs` is the shell's side of the socket,
`/var/lumen/lumend.sock` in its jail (`lumend`'s `link` part). It connects
when first asked, checks through the kernel (`SO_PEERCRED`) that root is at
the other end, says `hello`, and keeps the connection; a lost one is made
again at the next ask. A thread of its own does it all, so the home loop
never waits. Every ask is answered once within its deadline (2 s for the
connect, then 2 s each for the `hello`'s write and its answer, so up to
6 s; 60 s for `icons`): `lumend` absent, refusing, silent or speaking
anything but the protocol is an answer too, an error. A connect that hangs
(a `lumend` that stopped accepting) is left on its own thread, and asks
fail at once until it ends.

After its first list the launcher asks for `icons`. The answer goes to the
log as `lumend icons: <answer>`, for example
`lumend icons: changed, 81 copied, 0 refused` or
`lumend icons: no answer: no lumend`. If the jail may now read icons the
list lacked (`changed`, `recent`, or `unchanged` when the list found no
copy), the launcher lists again on a thread of its own and logs
`listed again: …`. If the answer said nothing of the copy (no `lumend`, a
refusal, no answer in time, `busy`), it asks again 10 s later, then 30 s,
then 90 s, and stops. `lumend`'s word of a copy made unasked
(`lumend icons: changed, …, unasked`, or `made moments ago, unasked`)
makes a new list too; the launcher hears it at the home loop's next pass
(a key, the clock's minute), and word that comes while a new list is on
its way brings another after it. If the kept connection ends (`lumend`
stopped or started again), nothing more comes unasked, so the launcher
asks again 30 s later, which connects again, and every 30 s after while
no `lumend` answers, ten asks at most; an answer then that says the copy
is there brings a new list. The tiles then take the new list's icons by
ID (`Home::set_icons`): nothing moves, no tile comes or goes, a tile the
new list lacks keeps its launch parameters, and the log says
`icons: <n> tiles took the new list's icons`. Without `lumend`, or with
the `icons` or `link` part off, the tiles keep what the first list found.

### How the shell finds the copies

`luna.rs` confines every icon to its owner's folder (shell-mvp.md, B3). It
tries two places, in order:

1. the icon in its folder, as before (developer-mode apps resolve here);
2. the same icon and folder under `lg-icons/`, mirrored, confined the same
   way: canonicalised and refused unless still inside the mirrored folder,
   which must itself still be inside `lg-icons/` (a `folderPath` with `..`
   in it cannot lead out).

Inputs are confined to `/usr/palm/plugins/inputapps`, then to its mirror.
LG Home's tile takes its icon from its `listApps` entry (`largeIcon`, else
`icon`, in its `folderPath`), confined the same two ways. The loader's
limits (a regular file, at most 1 MB, 512 px a side, opened without
blocking) still apply. No Rust code in the shell reads anything root wrote
except through that confinement and loader.

### The undo

* Turn the copy off: `tools/lumend.sh conf off icons`. No copy starts, the
  shell's ask answers `off`, and the copy already there stays until
  removed.
* Remove the copy: `rm -rf <app folder>/lg-icons <app folder>/lg-icons.new
  <app folder>/lg-icons.old <app folder>/lg-icons.lock`. The 26 tiles show
  their letters again at the next start. With the part on, the walk the
  removal wakes makes it again, so turn the part off first.
* Uninstall Lumen: the app folder goes, copy with it.
* Nothing else on the TV changes: a copy writes only inside Lumen's folder,
  but for its lock in lumend's own folder, makes no link, starts nothing
  that outlives it, and touches no setting. `lg-icons.lock` above is the
  old script's, left by a build from before lumend copied.

## Files

| File | What |
|---|---|
| `shell/crates/lumend/src/icons.rs` | the copy, its lock and `has_copy`, with their tests |
| `shell/crates/lumend/src/daemon.rs` | what starts a copy: the bus, the walk's paced copy, the shell's ask, and their tests |
| `shell/crates/lumend/src/main.rs` | `lumend icons` |
| `shell/crates/lumend-proto/src/lib.rs` | `icons` and its answers, `icons recent` |
| `shell/crates/lumen-shell/src/lumend.rs` | the shell's side of the socket |
| `shell/crates/lumen-shell/src/luna.rs` | the copy's root, the ask, the new list, confinement into the copy |
| `shell/crates/lumen-core/src/home.rs` | `set_icons`: the tiles take a new list's icons |

## Measured on the B9

2026-10-23, OLED55B9PUA, firmware 05.50.00, BusyBox v1.24.1; build 3a89955
on `claude/shell-timing`, with the script `lumend` replaced, making the same
copy:

* **By hand** over SSH as root, the first run printed
  `lumen-icons: changed, 81 copied, 0 refused` in 2.8 s, the second
  `unchanged` in 1.1 s. The copy held 83 files (81 icons, `.sum` and
  `status`), 816 KB, no links; `lg-icons` was the only new entry in Lumen's
  folder.
* **Through the jailed shell** (then Homebrew Channel's `exec`): 7.7 s, the
  tiles not waiting for it.
* **`30 tiles, 30 with icons`** (was 4): that count is of tiles given an
  icon path, the copy's or their own. 29 drew their icon. One still shows
  its letter: `com.open.hidden.menu`, a developer-mode app whose `icon.png`
  is not a PNG (`Invalid PNG signature.`), which the loader refuses, as it
  should.

`lumend`'s copy has been on the B9 since its `icons` part (status.md); the
walk's copy, the shell's ask over the socket and the new list have not yet
run on a TV.

## What the TV must still show

1. That the shell reaches the socket from its jail: `lumend try link`
   (depth.md, fact 9).
2. That an install is followed by 30 of 30 icons without a restart: the
   walk's copy after the install, or the shell's ask and its new list,
   `lumend icons:` and `listed again:` in the log.
3. That the bench's `lumend icons` after an install answers `changed`.
4. That a path the jail does not mount fails with "no such file", not
   "permission denied": the shell tries the copy only when the original
   cannot be resolved.
5. That the copy holds LG Home's icon,
   `lg-icons/usr/palm/applications/com.webos.app.home/assets/icon.png`,
   and that the LG Home tile draws it.
6. That a `lumend` restart while the shell runs is followed, within about
   30 s, by `lumend: connected` in the shell's log, and that a copy made
   by hand after a failed one brings `made moments ago, unasked` and a new
   list.

## Known limits

* `/media/developer` and `/media/developer/apps` are 0777, LG's developer
  mode's choice, and the copy does not check them: no IPK sets them, and
  refusing them would refuse every developer-mode TV. So a non-root process
  that can write `/media/developer` could, at the moment of a copy, move
  another root-owned folder into Lumen's place, or root-owned folders into
  the places of `usr`, `palm` or `applications` above it (a swap the folder
  checks would not see, since every folder it then finds is real, root's
  and at the right path). The copy would put its `lg-icons*` entries there,
  and remove or replace any `lg-icons*` entries that folder already had:
  PNG copies of at most 1 MB, 8 MB in all, and a status line; nothing
  executable, and nothing outside `/media/developer`.
* The three shared folders are every developer-mode app's. Installing
  another IPK packaged without `fix_modes.py` (`ares-package` writes 0777
  folders) can make them 0777 again. The copy then refuses, naming the
  folder, until an IPK with sane modes is installed or the `modes` part puts
  them right, which starts a copy. It fails closed; the icons already copied
  stay, and the walk's copies back off to one each 30 min.
* An icon path may name a PNG in another app's folder under the four
  roots; that PNG is then copied for it. These are app resources, not
  secrets.
* An app installed while the shell runs, with no install of Lumen, shows
  its letter until the shell next starts: `lumend`'s walk watches Lumen's
  folder, not the other apps', the bus starts a copy only when it comes up,
  and the shell asks again only after an answer that said nothing of the
  copy (10, 30 and 90 s later).
* A copy made by hand is told to the shell only through the walk, so with
  the `modes` part off the shell does not hear of it until its next start.
  A `lumend` that stays away for over five minutes after the connection
  ended is not asked again either.
* While the last good build is from before lumend copied, its
  `lumen-icons.sh` does not see `lumend`'s lock: `lumend` answers `busy`
  while a live script copies, but the script does not wait for `lumend`.
  The two can then overlap in `lg-icons.new` (step 2 above).
* A new list still on its way when the shell exits is not joined.
