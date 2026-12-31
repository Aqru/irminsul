> [!NOTE]
> This is a modified version of [Irminsul](https://github.com/konkers/irminsul), not the official one. Modified since 2026-12-29.
> `main` mirrors the original. `lab` holds the changes, one pull request per change. The changes were written with AI tools.
> The license is the same, [MIT](LICENSE). Please do not report problems of this version to the author of Irminsul.
>
> [What this program reads and what it does not do](#what-this-program-reads-and-what-it-does-not-do), also [in Russian](README.ru.md).

![Screenshot](docs/src/images/main-window.webp)

# What this program reads and what it does not do

The game receives the list of your characters and items from its server. This program reads that exchange on your own computer and saves the list to a file. It sends nothing to the game or its server.

This describes the `lab` branch as of December 31, 2026.

## What it reads

- **The traffic between the game and its server** on this computer: UDP, ports 22101 and 22102. It is encrypted. The program watches the start of the session, gets the session key and decrypts the messages in memory. It ships with a set of keys for this, `keys/gi.json`.
- From these messages it picks out characters, weapons, artifacts, materials and achievements. Three more parts are read only when they are turned on: fights, your Imaginarium Theater run, and today’s progress (resin, commissions, and your results in the current Spiral Abyss, Theater and Stygian Onslaught). Irminsul does not turn them on by itself. In the window you can turn on fights, “Record” is off until you do. The program that runs Irminsul in the background can turn on all three: ours turns on fights together with the items and leaves the other two off. Each part can be turned off separately. The other messages also pass through memory, but their contents are not saved.
- **The game’s log and web cache**, only when run with a window. It looks there for your wish history link so that you can copy it.
- **The names of running programs**, only in the background. This is how it knows whether the game is open. While the game is closed, it does not listen to the network.
- **Whether another copy of this program is already reading the game.** Only one of them reads at a time, the other waits and says so.

## What it does not do

- It does not read or change the game’s memory.
- It does not change the game’s files.
- It does not send packets to the game server or alter them.
- It does not press anything or play for you.
- It does not ask for your login or password.
- It does not send what it reads to anyone, including us. We have no server.

## When it goes online

- **In the background** (`--headless`, `--without-npcap`): never.
- **With a window**: only to check the wish history link it found, with a request to HoYoverse’s server.

## Why it needs admin rights

Windows does not let a program read network traffic without them. The one exception is running in the background with Npcap installed.

In the background without Npcap, Windows hands the program all network traffic of the computer, not only the game’s. Anything outside the game’s ports is dropped at once.

## What stays on disk

- The exported list, where you saved it. In the background it is `genshin_export_auto.json`, with a status file next to it that contains your UID.
- If fight recording is on, a `fights` folder next to it (`%APPDATA%\Irminsul\data\fights` for the window) has one file per fight: hits, skills used (including the 5 seconds before the first hit), character swaps, the team’s health, stats and effects, enemies and their health, and the gear of the characters in the fight. It contains no UID or nicknames, and other players’ characters are not named. The last 500 fights are kept.
- If reading the Theater is on, there is a `theater.json` file next to it: the act, Fantasia Flowers, refreshes, cards, characters and blessings of the run. It contains no UID or nicknames, and only the latest state is kept.
- If reading today’s progress is on, there is a `today.json` file next to it: how much resin you have and when the next point comes, how many commissions are done, and the season, difficulty and result of the three modes. It contains your UID, so that two accounts on one computer are not mixed up, and no nicknames. Only the latest state is kept.
- Logs for 7 days: `%APPDATA%\Irminsul\data\log`, or `C:\ProgramData\GenshinLab\log` in the background without Npcap. They do not contain your items.
- The wish history link is not written to the log, because it holds a temporary key.
- If you turn on “Log raw packets”, the decrypted messages are written to a file. It is off by default.

## How to stop and remove it

Close the window. In the background it exits by itself about a minute after the program that started it is closed. To remove everything, delete the program, the files you saved, and the folders `%APPDATA%\Irminsul` and `C:\ProgramData\GenshinLab`.

## Risk

HoYoverse has not approved this program. The [Terms of Service](https://genshin.hoyoverse.com/en/company/terms) prohibit reverse engineering and any use that is not expressly allowed. HoYoverse may restrict an account at its own discretion.

The program changes nothing in the game and does not act in it. We still cannot promise that you will not be penalized for using it. The decision is yours.

## Who we are

This is a hobby project. It is not affiliated with HoYoverse or COGNOSPHERE, and they have not reviewed or endorsed it. Genshin Impact and all game content belong to them.

If you are from HoYoverse and have concerns about anything here, please open an issue in this repository.

# Resources

- [Docs](https://konkers.github.io/irminsul)
- [Discord](https://discord.gg/aQqdZPHEpP)

# Introduction

Irminsul is a utility to extract data from Genshin Impact and export it for use with [Genshin Optimizer](https://frzyc.github.io/genshin-optimizer/) and web sites, applications, and utilities that use the [GOOD](https://frzyc.github.io/genshin-optimizer/#/doc) data format.

Irminsul utilizes packet capture instead of the common optical character recognition (OCR) that other [scanners](https://frzyc.github.io/genshin-optimizer/#/scanner) use. This allows it to be much quicker in exchange for 1. needing to run with admin/root privaleges (for the packet capture) and 2. needing to be run when genshin starts to observe the handshake with the server.

## Dependencies

To use the `pcap` capture backend, make sure to install a Pcap library (Npcap/WinPcap on Windows, libpcap on Linux). The released Linux binary has libpcap linked into it, so this only applies there when building Irminsul yourself.

## Command line options

Irminsul accepts a handful of command line options for advanced use cases:

- `--capture-backend <pktmon|pcap>`: chooses which capture backend to use. On Windows both `pktmon` (default) and `pcap` are available. On other platforms only `pcap` is available.
- `--no-admin`: skips the automatic elevation prompt. This can be useful when you prefer to launch the application without requesting higher privileges up front.

## Features

In it's current state Irminsul supports:

- Incredibly fast capture of all Genshin Optimizer supported data
  - Artifacts including "unactivated" rolls and reporting of initial values for rolls
  - Weapons
  - Materials
  - Characters
- Simple, clean UI
- Export settings to filter which data gets exported
- Exports data either to the clipboard or saved to a file

Planned features include:

- Achievement export
- Wish history export
- Real time data updates while game is running

## Thanks

Irmunsil is built upon the work of many others.

- [PJK136](https://github.com/PJK136) whose work on a [fork of `stardb-exporter`](https://github.com/PJK136/stardb-exporter) provided the main inspiration for Irminsul's development.
- [juliuskreutz](https://github.com/juliuskreutz) whose [`stardb-exporter`](https://github.com/juliuskreutz/stardb-exporter) provided the foundation for PJK136's work as well as providing some examples for how to wrangle [`egui`](https://github.com/emilk/egui).
- [hashblen](https://github.com/hashblen) whose [`auto-artifactarioum`](https://github.com/hashblen/auto-artifactarium) is used to interpret the network packets from Genshin.
- [IceDynamix](https://github.com/IceDynamix/) whose work on Honkai Star Rail network scanning is at the root of many of the Genshin and HSR network scanning utilities.
- [emmachase](https://github.com/emmachase) who wrote the packet capture library [`pktmon`](https://github.com/emmachase/pktmon) which Irminsul uses to allow packet capture without having to install a npcap driver as well as their contributions to some of the above projects.
- [Genshin Optimizer](https://frzyc.github.io/genshin-optimizer/) without which there would be no point in exporting data.
- [Inventory Kamera](https://github.com/Andrewthe13th/Inventory_Kamera) which was my introduction into artifact and character scanning and whose discord provided a collaboration environment that spawned Irminsul.
