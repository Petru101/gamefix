# gamefix

**Downloaded a game and it won't start on Linux? gamefix finds out why and fixes it.**

Point it at a game (an itch.io download, a zip, an installer, a disc image, a repack) or at a
Steam game that misbehaves. It reads the game's files, without running them, and works out
what the game needs that your system doesn't have:

- the old libraries it was built for, taken from Steam's runtime or your distribution's
  packages
- the program it really runs on: the right LÖVE, Java, Python or .NET, DOSBox for DOS games,
  Ruffle for Flash, EasyRPG for RPG Maker, ScummVM for classic adventure games, and emulators
  for console games (mGBA, ares, melonDS, Dolphin, PPSSPP, Flycast)
- for Windows games, a Proton that plays their intro videos and cutscenes (Valve's can't
  outside Steam), and the Windows parts old games expect (MFC, Visual Basic, XNA, PhysX)
- fixes for engine quirks: old Unity menus with no text, games that crash or lose their sound
  over a clash between libraries

It tells you in plain words what it found, gets what's missing, and sets the game up once.
After that you start it from your app menu or from Steam, like any other game. gamefix isn't
a launcher, and what it sets up keeps working even if you uninstall it.

## What it fixes

In more detail:

- **Missing old libraries.** Older native games need libraries that newer systems dropped
  (libssl 1.0, GTK 2, SDL 1.2, Allegro 5.0 ...). gamefix takes them from Steam's runtime for
  older games, or downloads them from Fedora's, Debian's or Ubuntu's packages, just for that
  game.
- **Games that crash or have no sound because of a library clash.** Examples: Unity games
  whose FMOD sound fails, programs with their own copy of a library the graphics driver also
  uses, and pygame bundles that can't play MP3.
- **Libraries newer glibc refuses** ("cannot enable executable stack").
- **RPG Maker MV and MZ games that stop with "Loading Error":** they ask for a file as
  `Ninja_00.png` when it's `ninja_00.png`, which only Windows forgives. gamefix adds the name
  the game asks for as a link next to the file.
- **Old Unity games:** blank menus with no text (no Arial font), quitting at once while Steam
  is open, and a one-colour screen on start.
- **Games another program runs**, set up with the right version of that program:
  - LÖVE games on the LÖVE version they were made for (0.8, 0.9, 0.10 or 11)
  - Java games on a Java version that runs them: new enough for what the game was built for,
    old enough for the parts of Java it uses that newer versions removed (downloaded for you,
    after asking, when none installed fits)
  - Python games in a Python of their own, with the packages they need
  - .NET games on Microsoft's .NET
  - DOS games in DOSBox Staging, GOG's DOS releases too (instead of the Windows DOSBox they bring)
  - Flash games in Ruffle
  - RPG Maker 2000/2003 games in EasyRPG Player
  - Game Boy games in mGBA
  - NES, Super Nintendo, Nintendo 64, Mega Drive, Master System, Game Gear, PC Engine and Atari
    2600 games in ares; DS games in melonDS; GameCube and Wii games in Dolphin; PSP games in
    PPSSPP; Dreamcast games in Flycast. PlayStation games are only reported: their emulators
    need the console's BIOS, which you'd have to copy from your own console
  - classic adventure games (LucasArts, Sierra, Beneath a Steel Sky ...) in ScummVM, even when
    they came with a DOS or Windows program
  - TIC-80 cartridges in TIC-80
- **Windows games:** it adds them to your app menu (started with Proton through
  [umu-launcher](https://github.com/Open-Wine-Components/umu-launcher), in a Wine prefix of
  the game's own) or to Steam with Proton, with the game's own icon. Games that aren't Steam's
  run with GE-Proton (downloaded if you have none): Valve's Protons can't play most game videos
  outside Steam. Games already set up with Valve's Proton keep it. For Steam games, it picks the
  Proton version that ProtonDB players' reports say works. For GOG and Epic games that
  [protonfixes](https://github.com/Open-Wine-Components/umu-protonfixes) has a fix for, it
  tells protonfixes which game it is. GOG games start the way GOG Galaxy
  starts them, and GOG's first-run helper is run once. It runs installers and installs from disc
  images once, then adds the installed game to your app menu or Steam; when an installer starts
  Microsoft's .NET setup, which hangs under Proton, gamefix stops it (Wine's own .NET stands
  in). XNA games packaged with ClickOnce (a `setup.exe` beside an `Application Files` folder)
  run straight from their files. Repacks (FitGirl's and the like) install
  with GE-Proton, whose memory layout their unpacker needs; optional parts you didn't download
  aren't offered, and the installed files are checked against the repack's own list. Games
  using RUNE's Steam emulator get the Wine settings it needs. Games whose controller code
  crashes under Wine as soon as a controller is plugged in (Bevy games and other Rust games built
  with gilrs before 0.6.8) start without controller support instead, playable with keyboard and
  mouse. Games packed in an Unreal Development
  Kit installer (`UDKInstall-<name>.exe`) are unpacked next to it instead. It can also add Windows parts an old game needs
  (MFC, Visual Basic 6, XNA 3.1 and 4.0, and whatever else winetricks can install) to its Proton
  setup. Games made with XNA 3.0 or older can't be helped: Microsoft no longer offers those, and
  gamefix says so.

A download that hasn't finished is caught before anything runs: gamefix says which files aren't
all there yet and leaves the game alone until they are.

gamefix doesn't change how a Steam game with Valve Anti-Cheat starts, Windows or Linux build, nor
a Linux game with other anti-cheat: changing what a game loads could look like cheating, and a ban
can't be undone. The one thing it will change for such a game's Windows build is which Proton Steam
uses, when you ask (`gamefix proton`). It also leaves alone Linux games Steam runs in its own container, which don't use your system's libraries.

When something can't be fixed, gamefix says so and why. Examples: anti-cheat that doesn't run
under Proton, a game's Microsoft Store version (it needs a part of Windows Proton doesn't have), a
download that's missing files, a web game, source code that has to be built first, an Android app,
a program for another processor.

## How to use it

The easiest way is Dolphin's right-click menu (KDE). Turn it on once:

```sh
gamefix right-click on
```

Then right-click a game's folder, its program, an installer or a disc image. A **gamefix**
submenu has these items:

- **Check what's wrong**
- **Fix and add to the app menu**
- **Fix and add to Steam** (or both)
- **Undo gamefix's changes**
- **Report a problem…**

The same from a terminal:

```sh
gamefix check <game folder or file> [--log <file>]
gamefix setup <game folder or file> [--menu] [--steam] [--log <file>]   # --menu if neither is given
gamefix undo <game folder or file>
gamefix proton <Steam game's folder> [<name>]             # its Protons to try, or switch to one
gamefix feedback [<game folder or file>]
gamefix moved <old folder> <new folder>                   # after moving a game's folder
gamefix allow-sandbox                                     # Ubuntu: see below
```

On Ubuntu 24.04 (and other systems where AppArmor restricts sandboxes), Windows games can't
start from the app menu until umu-run is allowed, and the fixes for old Unity games (blank
text, "Player is already running") don't work from it until bwrap is: `gamefix check` and
`gamefix setup` say so, and `gamefix allow-sandbox` adds the rule for both once (it asks for
your password). Steam shortcuts don't need it.
Without Steam, Windows games still get app-menu entries: they run with GE-Proton through
umu-run, both downloaded the first time. Steam installed from Flathub can't run gamefix's shortcuts (its sandbox can't reach what the
fixes use), so gamefix sets games up for the app menu there.

A game that fails to start may say why in what it prints: save that to a file and pass it with
`--log`. A library or Windows file it names as missing is then fixed like any other.

Moved a game you set up to another folder or drive? Move it first, then run `gamefix moved`
with both places: its app-menu entry, Steam shortcut and gamefix's records follow it.

Steam has to be closed while gamefix changes Steam's settings, because Steam rewrites them
when it quits. From the right-click menu, gamefix offers to close Steam for you.

While an installer runs, your drives show up in it as on Windows: every drive mounted under
`/run/media`, `/media` or `/mnt` gets a letter (D:, E: ...) and its name, so you pick where the
game goes. For a drive Wine can't name by itself (NTFS, FAT, exFAT), gamefix puts a small
`.windows-label` file at its top during the install and removes it after. Z: (Wine's view of
the whole Linux system) is hidden during the install and comes back after.

The installer's Windows settings, and the game unless you pick another drive, go into
`~/Games`. To use another folder (it must be on a Linux drive, not NTFS or FAT):

```sh
gamefix games-folder <folder>
```

## What it changes

gamefix prefers changes that work from any shortcut, made where they belong:

- **In the game's folder,** only small fixes, each one reversible:
  - marking the program executable
  - rewriting a launcher script saved with Windows line endings (the original is kept)
- **In the shortcut,** settings and libraries for that game:
  - an app-menu entry in `~/.local/share/applications`
  - a Steam shortcut, or the Steam game's own launch options (fixes for a game's Linux
    version turn themselves off if you later switch it to Proton in Steam)
- **In gamefix's own folders** (`~/.local/share/gamefix`): libraries, runtimes, fonts, links
  that let a ClickOnce game run under its files' real names, and Wine prefixes for games that
  need one of their own (undo keeps those: your saves are in them).

Every change is recorded, and `gamefix undo` takes it back. Shared downloads stay after undo
because other games can use them: LÖVE builds, .NET, Python and Java runtimes, GE-Proton,
and Flathub apps.

gamefix never runs a game's files to find out what's wrong; it only reads them. It downloads
only what a fix needs: distribution packages, LÖVE's own builds, Microsoft's .NET, Python
builds, GE-Proton, umu-launcher (when the system has no umu-run), RPG Maker's runtime package,
Windows parts through winetricks, Microsoft's XNA installer (from the Internet Archive's copy,
checked against winetricks' checksum, unless the game brings one) and Java (Eclipse Temurin,
from adoptium.net).
Before installing an app from Flathub or downloading Java, it asks.

## Reporting problems

Use **Report a problem…** in the right-click menu, or `gamefix feedback <game>`. You write what
went wrong. gamefix adds its report on the game, what it last did and what it changed, plus one
line about your system: the distribution, your graphics card's maker, and whether Steam's
runtime for older games is there.

Your home folder's path, your user name and your Steam account number are taken out first.
Then you see the whole text and decide whether to send it. Reports go to gamefix's own server
on Cloudflare; what it keeps is at <https://gamefix.petru101.workers.dev/privacy>. Issues here
on GitHub are welcome too.

## Status

gamefix is young. It's built and tested on Bazzite (Fedora) with KDE Plasma, against several
hundred itch.io games from 2014 to 2025 run in a virtual machine, and the author's own Steam
library. It's written for any distribution and checked in virtual machines with Ubuntu 24.04
and 26.04, Fedora 44 and Arch; other distributions are untested. The right-click menu
needs Dolphin. On other desktops, use the commands; results show in a notification.

## Building

gamefix is Rust with only the standard library:

```sh
cargo build --release
```

That gives `target/release/gamefix`, which uses your system's glibc. `run/build.sh` makes the
static build, which runs on any distribution. It uses the GNOME 50 SDK and its Rust extension
through flatpak, and is written for the author's distrobox (`host-spawn`).

gamefix runs on the host, not in a sandbox. It has to see the system's libraries, and the
fixes it writes start games with them.

`server/` is the Cloudflare Worker that receives reports (Workers + D1).

## Third-party data

`data/protondb-proton.tsv` and `data/protondb-options.tsv` are derived from ProtonDB's reports
export ([bdefore/protondb-data](https://github.com/bdefore/protondb-data)) under the
[Open Database License](https://opendatacommons.org/licenses/odbl/1-0/). They're made by
`tools/protondb-tables.py`, and are under the same licence.

`data/umu-fixes.tsv` is derived from [umu-database](https://github.com/Open-Wine-Components/umu-database)
(GPL-3.0) and the list of fixes in [umu-protonfixes](https://github.com/Open-Wine-Components/umu-protonfixes)
(BSD-2-Clause). It's made by `tools/umu-table.py`.

## Made with AI

Most of gamefix's code and this README were written by Claude (Anthropic's AI). Its author
designed it, directed every change and tests it on real games.

## License

GPL-3.0-or-later (`LICENSE`).
