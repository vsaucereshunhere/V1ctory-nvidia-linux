victory-linux-nvidia: TESTER BUILD
==================================

A runtime that runs the executable of an Xbox Series X|S title, using the
game files YOU supply, on Linux with an NVIDIA RTX graphics card, through Wine.
It is a preview for testers: expect visual bugs, crashes and long first runs.

Only use a copy of a title you own, dumped by you from your own console.
This download contains no game files and no game assets, and it must not be
used to share any. Please do not upload game files or screenshots that show
game assets.


WHAT YOU NEED
-------------
  * Linux, 64-bit, with an NVIDIA RTX card and a recent NVIDIA driver with
    Vulkan (check with: vulkaninfo --summary).
    Tested on an 8 GB laptop card (RTX 4070 Laptop) at 1080p. Cards with
    more video memory are very welcome: the default memory settings were tuned
    for 8 GB and have not been tried on larger cards.
  * Wine 10 or newer (tested: wine-staging 11.22) and winetricks.
      Arch / Manjaro:          sudo pacman -S wine-staging winetricks
      Fedora:                  sudo dnf install wine winetricks
      Ubuntu / Debian / Mint:  install a recent Wine from WineHQ, then: sudo apt install winetricks
  * About 15 GB of free disk space for the Wine prefix and the caches.
  * An internet connection for the first launch (winetricks downloads
    Microsoft's d3dcompiler_47).
  * DXVK's dxgi.dll (64-bit). See "DXGI" below.
  * Your own dump of the title: the folder that holds game_scarlett_master.exe
    and shaders.rpf.


HOW TO RUN
----------
1. Unpack the archive anywhere:
       tar -xzf victory-linux-nvidia-*.tar.gz
       cd victory-linux-nvidia-*

2. Run it with the path to YOUR dump:
       ./start.sh /path/to/your/dump
   The path is remembered, so later you only need ./start.sh.

   The first launch does the one-time setup by itself: a Wine prefix in
   ~/.local/share/victory-linux-nvidia, the bundled DLLs, d3dcompiler_47 from
   winetricks, and the translation of the title's shaders (several minutes).
   Then the game starts.

3. The FIRST RUN STUTTERS a lot, because graphics pipelines are compiled while
   you play. Watch the opening for a few minutes, then close the window (or
   press Ctrl+C in the terminal).

4. Run ./start.sh again. It now builds every pipeline the first run found
   before the game starts. This can take up to about 30 minutes, once (and
   again after an update). Later launches start within seconds and run
   more smoothly.

Everything the game writes (the Wine prefix, caches, saves, logs) goes to
~/.local/share/victory-linux-nvidia. Set VICTORY_LINUX_WORK to use another
folder. Delete that folder to start over.


DXGI
----
The release does not include DXVK's dxgi.dll. Put the 64-bit one in the
dlls/ folder of this archive (from the DXVK release, the x64 dxgi.dll), or
install Proton Experimental in Steam, which start.sh uses when dlls/ has no
dxgi.dll. Without one, start.sh stops with a message.


FASTER (OPTIONAL, RECOMMENDED)
------------------------------
Wine's stock server spends a large share of the CPU on the title's memory
mappings. A patched server fixes that. Build it once (about 10 minutes):
    ./linux/build-wineserver.sh
It needs git, gcc, make, flex and bison (Arch: base-devel git; Fedora:
gcc make flex bison git; Ubuntu/Debian: build-essential flex bison git).
start.sh uses it automatically. Run the script again after a Wine update.

Close your browser and other GPU-heavy programs. The title only gets the
video memory the desktop leaves free.


SETTINGS
--------
The defaults are the ones the developer tested: Series X profile, 1080p output,
no frame-rate cap, DLSS and frame generation off. Their memory limits assume
about 8 GB of video memory. Other settings are in linux/play.sh (environment
variables such as CONSOLE=series-s). Changing them is at your own risk.


WHAT TO SEND BACK
-----------------
Please report these, with the log from ~/.local/share/victory-linux-nvidia/logs:
  * GPU model and video memory, NVIDIA driver version, CPU, RAM
  * Wine version, whether the patched server was built, whether Resizable BAR is on
  * The time in the game where you saw a problem, and what you were doing
  * Frame rate in the city and in the open, if you can (the window title shows
    it: fps, ms per frame, draws per frame)
  * Crashes: the last lines of the log, and whether it closed by itself
  * Visual problems: what, where, and the time of day in the game. Describe
    them; do not send game assets.


KNOWN GAPS
----------
  * Not every visual effect is right yet. Please report what you see.
  * Ray tracing and frame generation are not used.
  * Only NVIDIA RTX cards are tested. AMD and Intel are not supported.
  * The first run of every new build stutters while pipelines compile.


BUILDING FROM SOURCE
--------------------
The source of this build is in source/ (a tarball of the tree, GPL-3.0-or-later).
Rebuild victory.exe with the paths remapped, so no home folder is inside it:
    CARGO_ENCODED_RUSTFLAGS="$(printf '%s\x1f%s' \
      "--remap-path-prefix=$PWD=/src/victory-linux-nvidia" \
      "--remap-path-prefix=$HOME=/build")" \
      cargo xwin build --release --locked -p victory --target x86_64-pc-windows-msvc
(cargo-xwin, clang and lld are needed to build on Linux.)
The vkd3d-proton DLLs are built from source/ with dlls/vkd3d-proton-local.patch
applied to upstream commit 71cae09 (see dlls/SOURCES.txt).


LICENCE
-------
GPL-3.0-or-later (LICENSE). vkd3d-proton: LGPL-2.1 (dlls/LICENSE-vkd3d-proton).
Wine and winetricks are installed separately and keep their own licences.
