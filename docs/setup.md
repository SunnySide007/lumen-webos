# Setup

## 1. Development machine

* **Docker** (Docker Desktop on Windows or macOS). The build container
  (`docker/Dockerfile`) holds the webOS cross-toolchain, Rust, LG's packager and
  the linters; `tools/dev.sh` runs commands in it.
* **Git Bash** on Windows, for the `tools/*.sh` scripts.
* **Python 3** from python.org, for the tools that call `python`. Windows's
  Store alias answers to `python` without being Python; turn it off in
  Settings › Apps › Advanced app settings › App execution aliases.
* Optional, for the simulator on Windows: PowerShell 7, Rust (rustup) and the
  Visual Studio C++ Build Tools. `tools/sim.ps1` downloads the official SDL2
  release on first use.

Then, in the clone, turn on the pre-push hook that runs `make check` before
each push:

```sh
git config core.hooksPath .githooks
```

## 2. SSH access to the TV

Lumen talks to the TV over SSH with a key, never a password. With Homebrew
Channel installed and SSH enabled in its settings:

1. Make a key on your computer, used only for the TV:

   ```sh
   ssh-keygen -t ed25519 -f ~/.ssh/lumen_tv -C lumen-tv
   ```

2. Add the **public** half (`~/.ssh/lumen_tv.pub`) to the TV's
   `/home/root/.ssh/authorized_keys` with Homebrew Channel's documented SSH
   setup. Once a key is
   installed, Homebrew Channel turns off its default password.
3. Copy `.env.example` to `.env` and set `TV_HOST` to the TV's address. A DHCP
   reservation on your router keeps the address from changing.
4. Check it:

   ```sh
   tools/tv.sh check
   ```

   `tools/handoff.sh check` goes further: Docker, Python, the key, the TV,
   and the files that live outside git (section 6).

## 3. Survey the TV (read-only)

```sh
tools/recon.sh
```

This runs [tools/recon/device.sh](../tools/recon/device.sh) on the TV, which
only reads: firmware, hardware, graphics libraries, system apps, settings,
mounts, boot hooks, and input, Bluetooth, USB, network and audio devices. The
raw output stays in `tools/out/` (git ignores it); a redacted copy, with serial
numbers, MAC addresses, local IPs, account identifiers and Bluetooth device
names removed, goes to `docs/device/`. Read it before committing it.

## 4. Build, install and run

```sh
tools/dev.sh make ipk
tools/tv.sh install dist/io.github.sunnyside007.lumen.shell_0.0.1_arm.ipk
tools/tv.sh launch io.github.sunnyside007.lumen.shell
tools/tv.sh log
```

`hello-gles` shows the GPU name, GL version and live frame times on screen.
Press BACK to leave it. `tools/tv.sh remove io.github.sunnyside007.lumen.shell` uninstalls it.

## 5. TV settings that matter later

* **Quick Start+ off** (Settings › General › Additional settings): with it on,
  the TV never boots fully, and boot hooks only run after a real restart.
* **Automatic software updates off**, and Homebrew Channel's *Block system
  updates* on. A firmware update can remove root.

## 6. Another PC, or one that died

A clone brings everything in git. These live only on the PC that used
them:

| What | Where | Reaches another PC by |
|---|---|---|
| The TV's address and key path | `.env` | `tools/handoff.sh export`, or `.env.example` again |
| Guard's owner rules | `private/guard/owner.txt` | export, or `tools/guard.sh owner pull` from the TV |
| The owner's Top Shelf art | `shell/assets/art-owner/` | export |
| Raw surveys, bench runs, last good builds, restore archives | `tools/out/` | export; `tools/bench.sh last-good` makes a last good build again |
| Backups of the TV | `~/Documents/Lumen-backups/` | export takes the newest; `tools/backup.sh` makes another |
| The PC's TV key | `~/.ssh/lumen_tv` | never: each PC makes its own (section 2) |
| Lumen Remote's key and CA | `~/.lumen/remote/` | never: `tools/remote.sh keygen`, then `install`, and a new CA (`tools/remote/ca.sh`) |

`tools/handoff.sh export` puts the movable ones in one file, encrypted with
a passphrase typed twice, and refuses a place inside the repository. It
never takes a PC's private key, and leaves out every link it finds where
the files are (a junction too), saying which; it fails rather than leave
out a file it cannot read. The file holds the TV's Wi-Fi password and
sign-ins, and the backup inside it holds the TV's own SSH host keys and
root's `.ssh` folder, in archives export does not look into, so keep it off
shared folders. `import` checks every file against the archive's list
before it places any, places nothing but `.env`, `private/`,
`shell/assets/art-owner/` and `tools/out/` (never anything of git's), and
never replaces a file: one that differs from the one here waits in
`tools/out/handoff/` to compare.

**Both PCs at hand.** Make the new PC's key (section 2), and bring its
`~/.ssh/lumen_tv.pub` to the old PC. There, with D: a USB stick:

```sh
tools/handoff.sh add lumen_tv-new.pub   # the TV takes the new PC's key too
tools/handoff.sh export /d/lumen.handoff
```

Then on the new PC:

```sh
tools/handoff.sh import /d/lumen.handoff
tools/handoff.sh check
```

**The old PC is gone.** The TV takes only its key, which nobody has any
more. On the TV, open Homebrew Channel, then Settings, and turn Telnet on;
if it does not answer, unplug the TV for 30 seconds and start it again.
Then, on the new PC, with its key made and `.env` filled in:

```sh
tools/handoff.sh rekey
```

It adds this PC's key over Telnet, checks that SSH takes it, and turns
Telnet off again over SSH. Telnet is a root shell for anyone on the
network, without a password, so it stays on for those minutes only. If
rekey stops for any reason before it finds port 23 closed, Ctrl-C
included, it says that Telnet may still be on: turn it off in Homebrew
Channel's settings, or run `rekey` again once SSH takes the key. Then
bring back what the TV holds (`tools/guard.sh owner pull`, a new
`tools/backup.sh`, `tools/bench.sh last-good`), and retire the dead PC's
key once the owner says so:

```sh
tools/handoff.sh keys                         # every key, by fingerprint
tools/handoff.sh forget SHA256:<fingerprint>  # the dead PC's
```

`add`, `rekey` and `forget` each keep `authorized_keys` as it was beside it
on the TV. This PC's key is the one SSH logs in with, `~/.ssh/lumen_tv`
(`TV_KEY`): `rekey`, `forget` and `check` refuse when its `.pub` holds
another key. `forget` never takes this PC's key; a dead PC's Lumen Remote
line goes with `tools/remote.sh remove`. `add` never takes Lumen Remote's
key, which only ever gets its own restricted line, and a key that is only in
a line commented out does not count as there.
