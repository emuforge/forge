# forge

What every [emuforge](https://github.com/emuforge) emulator shares: the data
formats and their checks, the parts of a compatibility lab that know nothing
of a console, what their apps share, the tools that compare a port with its
base, and the workflows.

## How it fits together

```
a person's lab ── pictures ──> a release of <emulator>-compatibility
       │                                   │
       └── results, pull request ──> <emulator>-compatibility ──> its Pages: the pictures shown now
                                           │
                                          hub ──> one API for every emulator
                                           │
                                  emuforge.github.io ──> the site
```

**No workflow runs a commercial game**: none can have one. (Test programs and
homebrew whose licenses allow it are different.) People run them, on their own
machines and their own discs. Workflows check what is sent and publish it.

| Repository | What |
|---|---|
| `forge` | this one |
| [`hub`](https://github.com/emuforge/hub) | finds the emulators and makes one API of their databases |
| [`emuforge.github.io`](https://github.com/emuforge/emuforge.github.io) | the site, made from the hub's API and each emulator's `docs` |
| [`harness`](https://github.com/emuforge/harness) | where people and their agents start |
| `<emulator>` | an emulator, with its lab's adapter and its documentation |
| `<emulator>-compatibility` | its database: `emulator.json`, `titles.json` and `results/` ([`src/data.rs`](src/data.rs)) |

Git holds text. Pictures are in releases, where nothing is lost, and the
newest of each title are on the database's own Pages, which is made again
from nothing each time. A browser cannot fetch a release's files, so the
site only ever reads Pages.

## Adding an emulator

The [harness](https://github.com/emuforge/harness) does it:
`./harness new` starts one, and its `guides/` say what an emulator has to be
and how one is ported. Start there for any other work on emuforge too.

The hub finds an emulator by its database's `emulator.json`. Nothing else has
to change.

## `forge-lab`, the crate at the root

`forge check DIR` checks a database and `forge media DIR` lists the pictures
its site shows. It needs no C compiler.

```
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

## The other crates and tools

| | What |
|---|---|
| [`forge-app`](crates/forge-app) | what standalone apps share: the [basics](https://github.com/emuforge/harness/blob/main/guides/frontends.md#the-basics) (keys, double click, keyboard, messages, title), the window (OpenGL, or Metal on macOS), sound, the log, savestate slots, screenshots, saves and other files, and the player's local time, for cartridges and consoles with a clock. Its `standalone` is the whole app for a stepped console: an emulator gives it a description of itself and its core. Its `session` is one running game without a window (its saves, slots, settings and controls), which the standalone app, a front end's game and the `library` (a game that its caller steps, for the C API) all use. With `--play-record FILE`, the app writes what a person's session did when it ends, for a lab to report: how long the console ran, when its first picture of more than one colour came, for how many frames the player held something, and why the game stopped, if it did, with no file's name and no picture; its `control` is everything that can be done with a running game, as Rust and as JSON messages, which a program sends through a Unix socket (`--control`) or, launching the core, on standard input and output (`--core`). A front end can draw its own menu over a game (`shell::GameMenu`) with the same calls, and a bar over a game that goes on (`shell::GameBar`, such as a co-op room, with its hotkey, the pointer, the wheel, and the pixels it takes from the bottom of the window). `mic` is a microphone in one channel at 48 kHz, an echo cancelling one where the system has it. A core can say how its game is played (`Console::hints`: each control on a gamepad and what it does in this game), which the menu shows on a page of its own and `info` gives as `hints`. The core can also have sticks, with up to 32 buttons, which can be a stick's directions too; rumble; a reset button (F9); controllers that are plugged in and out; the player's own saves for each port (memory cards, Controller Paks); the mouse, for light guns and paddles; more keys; and discs, which it opens with `forge-disc`. A core that has none of them does no work for them in a frame. Its frames, pictures and states can fail: the app then stops the game, says why and writes no state. The program ends with 0, 1 when the game did not start, 2 when the command line is wrong, or 3 when the game stopped with an error (at once with `--frames`). On Android it is the same app in an activity of its own (`standalone::Activity`), with gamepads, rumble and the system's file picker, and a front end can run one game after another in it, show a list to pick from, have the system's keyboard for its text fields (`View::keyboard`) and its bar over a game there too. Files that are opened another way than by their paths, such as a picked one, are `forge-disc`'s `opened`. On Linux, it reaches PulseAudio and PipeWire through `forge-pulse`. `cpal` plays through ALSA where there is no such server, and on other systems. On Linux it needs `libasound2-dev` and `libudev-dev` |
| [`forge-c`](crates/forge-c) | emuforge's core interface in C: [`emuforge.h`](crates/forge-c/include/emuforge.h), and `forge_c::export!(CORE)`, the one line that gives an emulator's library its functions. A program opens a game, steps it a frame at a time with each player's input, takes its picture, sound and states, and does everything else with the control messages as JSON (`emuforge_call`), whose events it reads (`emuforge_next_event`). Only the interface's names are exported, and no panic crosses into C. It is for a stepped core. [`examples/step.c`](crates/forge-c/examples/step.c) is a small program, which `tools/c-example.sh` builds and runs, as CI does. The specification is the harness's [cores and front ends](https://github.com/emuforge/harness/blob/main/guides/frontends.md#the-session-and-its-control) |
| [`forge-wasm`](crates/forge-wasm) | emuforge's core interface for WebAssembly: `forge_wasm::export!(CORE)` turns any stepped, CPU-rendered core into a standalone `wasm32-unknown-unknown` binary with zero host imports, no Emscripten runtime and no `wasm-bindgen`. Ships a zero-dependency JS/TS client ([`js/emuforge-wasm.mjs`](crates/forge-wasm/js/emuforge-wasm.mjs), `.d.ts`) including `mapGamepad` and `createAudioPlayer` (continuous ring-buffered `AudioWorklet` with dynamic rate control), checked in CI by `tools/wasm-example.sh` and packaged by `release/build-wasm.sh` |
| [`forge-testcore`](crates/forge-testcore) | the test core: a console that needs no game (any `.test` file), with known pictures, sound, input, states, saves, settings and memory. Its pictures say which frame they are and what was held (`read`), so that a front end's test can check that it showed each frame once, with its input. Its library has the C API, and its program is the standalone app. Its tests run forge-app's `library::check`, which says whether a core keeps to the interface, and the C API as C calls it. `cargo run -p forge-testcore --example step -- FOLDER` is a small program in Rust |
| [`forge-stream`](crates/forge-stream) | playing a game that runs on a server, the same in an app and in a page: the game socket's messages (`game`), the room's (`room`: seats, the links to play and to watch, chat, the next game, and per-member transport status `Member::transport` / `RoomState::webtransport` / `RoomState::fell_back_to_ws`), the stream's receiving side (`selkies`, Selkies' WebSockets protocol, including `_ping,1`/`_pong,<n>` proxy-safe RTT from [`selkies-project/selkies`](https://github.com/selkies-project/selkies) `ee2d3e7ae`, MPL-2.0), what a player's decoder takes, with the encoders it falls back to (`caps`), and the codec string a decoder is configured with (`codecs`, ported from Selkies' web core, MPL-2.0, by the Selkies project's authors), as state machines without sockets or threads. With `native`, the app's side: the sockets on threads (both WebSockets and `native::wt`, a QUIC/HTTP/3 WebTransport client using `quinn`, `web-transport-proto`, and `selkies-wt` Reed-Solomon FEC video datagrams + unreliable Opus audio datagrams, with `wt::probe` for the UDP smoke test and `Stream::swap_media` for live in-session transport switching), libopus, and H.264, H.265, AV1 and VP9 at 4:2:0 (`native::Auto`, including one-shot first key frame retry and Media Foundation resize/COM/System32 hardening ported from `selkies-project/selkies` `ee2d3e7ae` / `c5e0fac39`, MPL-2.0; `native::decodes` says which of them this machine decodes) with the system's decoder: NVDEC or VAAPI on Linux, and NVDEC, D3D11VA or DXVA2 on Windows, through the system's FFmpeg, opened at run time and never linked (`native::hardware`), VideoToolbox, built into macOS and iOS (`native::videotoolbox`), and Android's `MediaCodec` (`native::mediacodec`). An app can draw the pictures of `MediaCodec` and of VAAPI from the GPU's memory without a copy (`native::Auto::for_gpu`, `native::images`, and forge-app's `Screen::hardware`). openh264 on the CPU decodes H.264 where there is none, and takes over from one that fails, at the same key frame or the next; for the other codecs, and for 4:4:4, `native::Decoder::refused` says that there is no picture. Windows' Media Foundation is used only when `EMUFORGE_HWDEC` names it; `EMUFORGE_HWDEC=off` is openh264 alone. Another decoder plugs in at `native::Decoder`. Built for `wasm32-unknown-unknown`, it is the module of a page's stream worker, with no imports (`wasm`). `cargo run -p forge-stream --features native --example probe -- HOST:PORT` plays a session's stream for a few seconds, and `--example decoders` says which codecs a machine decodes, and with a stream (`.h264`, `.h265`, or `.ivf` with AV1 or VP9) compares its decoders with openh264, or with the pictures given by `--reference`: pictures, CPU time and delay; `--example cameras -- KIND` says what the cameras of a room cost. forge-app's `--example stream_pictures` does that on a phone, with the pictures drawn as the app draws them |
| [`forge-disc`](crates/forge-disc) | CD and DVD-ROM images for any console: a cue sheet with its files, an `.iso`, or a CD/DVD CHD, as tracks, raw sectors, 2,048-byte user sectors, 2,064-byte ECMA-267 DVD Data Frames, and ECMA-167 / OSTA UDF volumes. Hard disks in CHDs (`HardDisk`, with their `GDDD` geometry) are read a sector at a time, and `ChdHeader` reads any CHD's header, with the SHA-1 that MAME's sets list, without the rest. Images can be in a ZIP, which is not unpacked as a whole. `Disc::open` reads a ZIP through once and finds damage, and is what runs a disc. `Disc::open_start` only finds out which disc it is, without that. A front end opens one, and a core only asks for sectors |
| [`forge-ata`](crates/forge-ata) | an ATA (IDE) hard disk as a board sees it: the task file, IDENTIFY DEVICE, READ/WRITE SECTORS and MULTIPLE, READ/WRITE DMA, SET FEATURES and the rest of an ATA-4 drive's commands, PIO and DMA transfers, BSY/DRQ/INTRQ in the board's own ticks, over a `forge-disc` hard-disk CHD that is never written (what a game writes is kept in memory and in the savestate). From the public ATA standards |
| [`forge-scsi`](crates/forge-scsi) | SCSI targets as a board's SCSI controller sees them, a phase and a byte at a time (`Target`), so any controller chip is written over it; and a SCSI-2 CD-ROM drive over `forge-disc` with TOC, sub-channel and CD audio. From the public SCSI-2 standard |
| [`forge-state`](crates/forge-state) | savestates: one function for each type saves and loads it, in sections with versions, and files that name their game and show damage |
| [`forge-z80`](crates/forge-z80) | the Zilog Z80 (with optional Z180 / HD64180 extended `ED` mode), exact to each bus cycle, for any machine that has one: our own implementation from public documents, checked with SingleStepTests' set and z80test. It asks the machine for `/INT` only from when the machine says that it can go low, and skips the NOPs of a halted CPU. sgemu, msemu, and cabemu use it |
| [`forge-z8000`](crates/forge-z8000) | Zilog Z8002 (non-segmented Z8000) 16-bit CPU: the whole instruction set with block and string instructions, interrupts, traps and both modes, the manual's cycle counts, and idle loops passed exactly |
| [`forge-sn76477`](crates/forge-sn76477) | TI SN76477 complex sound generator: both oscillators, noise and its filter, mixer, one-shot, envelope and amplifier, set by the resistors and capacitors around the chip |
| [`forge-sn76489`](crates/forge-sn76489) | the SN76489 sound chip, TI's and the one in Sega's video chips, made in batches at its own clock. sgemu and msemu use it |
| [`forge-saa1099`](crates/forge-saa1099) | the Philips SAA1099 stereo sound generator: six tones, two noises and two envelopes, from its data sheet. cabemu's Xor World uses it |
| [`forge-tms9918`](crates/forge-tms9918) | TI's TMS9918A video chip and its PAL TMS9929A, drawn lazily and exact to the dot: only register writes, status reads and the frame's end make it draw, and the CPU's writes to its memory wait for the drawing. sgemu uses it |
| [`forge-planar`](crates/forge-planar) | tile rows kept as bit planes (one, two or four) to the colour numbers of all 8 dots at once, in one 64-bit number, for any video chip that has them. forge-tms9918 and msemu's VDP use it |
| [`forge-mb88xx`](crates/forge-mb88xx) | Fujitsu MB8840-series 4-bit microcontrollers (MB8841 to MB8844): all instructions, timer, serial buffer, ports and interrupts, counted in machine cycles |
| [`forge-mos6522`](crates/forge-mos6522) | MOS 6522 VIA: both ports with their handshake lines and latches, both timers, the shift register and the interrupt flags; it takes many cycles at once |
| [`forge-mcs48`](crates/forge-mcs48) | the Intel MCS-48 (8048, 8049, 8050), exact to each machine cycle, for any machine that has one, and an assembler for it (`asm`, the `mcs48-asm` command), so that a console's program of our own is source built without outside tools. odemu uses it |
| [`forge-6502`](crates/forge-6502) | the MOS 6502 with its decimal mode, and the Ricoh 2A03's version without it, exact to each bus cycle, for any machine that has one: our own implementation from public documents, checked with SingleStepTests' set. No published emulator uses it yet |
| [`forge-r3000`](crates/forge-r3000) | the MIPS R3000A processor, COP0, and 4 KiB instruction cache, for any machine that has one: our own implementation from the MIPS I manuals and public docs, checked with SingleStepTests' set, with machine hooks on `Bus` and configurable `PRId`. ps1emu and ps2emu's IOP use it |
| [`forge-mips3`](crates/forge-mips3) | the MIPS III 64-bit processor as the IDT R4600 and R4700 have it: the integer unit, COP0 with the 48-pair TLB, Count/Compare timer and exceptions, and the COP1 FPU with all four rounding modes, either byte order, for any machine that has one: our own implementation from IDT's R4600/R4700 manual. cabemu's Killer Instinct boards use it |
| [`forge-ym2413`](crates/forge-ym2413) | Yamaha's YM2413 (OPLL) FM sound chip, made in batches at its own clock, from measurements of the chip. Its built-in instruments come in as data: [`forge-opll-patches`](crates/forge-opll-patches) has the YM2413's (MIT, ported from emu2413; the rhythm instruments are a guess, from the VRC7). msemu uses it |
| [`forge-ym2149`](crates/forge-ym2149) | Yamaha's YM2149F SSG, a relative of the AY-3-8910: three squares, noise and an envelope, as the Sunsoft 5B has it. No published emulator uses it yet |
| [`forge-m68000`](crates/forge-m68000) | the Motorola 68000 CPU, written from public Motorola manuals and verified against SingleStepTests, lifted from ngemu |
| [`forge-m6809`](crates/forge-m6809) | the Motorola MC6809 / MC68A09 8-bit CPU, exact to each E-clock bus cycle, lifted from vexemu |
| [`forge-ym2610`](crates/forge-ym2610) | Yamaha's YM2610 (OPNB) audio synthesizer (4 FM, 3 SSG via `forge-ym2149`, 6 ADPCM-A, 1 ADPCM-B, timers A/B), lifted from ngemu |
| [`forge-ym2151`](crates/forge-ym2151) | Yamaha's YM2151 (OPM) 8-channel, 4-operator stereo FM synthesizer with LFO, channel 7 noise, timers A/B, and CT1/CT2 |
| [`forge-oki6295`](crates/forge-oki6295) | OKI MSM6295 4-channel 4-bit ADPCM voice synthesizer with phrase table ROM reads, 9-level attenuation, and Pin 7 clock divider |
| [`forge-ym2203`](crates/forge-ym2203) | Yamaha's YM2203 (OPN) 3-channel, 4-operator FM synthesizer with 3-channel SSG via `forge-ym2149`, timers A/B, and prescaler registers (`$2D`/`$2E`/`$2F`) |
| [`forge-m6800`](crates/forge-m6800) | Motorola MC6800 / MC6802 / MC6808 / MC6801 / MC6803 and Hitachi HD63701 8-bit CPU family with 16-bit `D` ops, HD63701 bit-manipulation ops, internal 128-byte RAM, and 16-bit free-running timer/IRQ |
| [`forge-qsound`](crates/forge-qsound) | clean-room Capcom QSound DL-1425 DSP HLE synthesizer (16 PCM voices, 3 interleaved 8 kHz ADPCM channels, 1024-sample echo delay line, constant-power stereo pan, zero external DSP ROM required) |
| [`forge-namco-wsg`](crates/forge-namco-wsg) | Namco Wavetable Sound Generator supporting 3-voice PROM (`Wsg3`), 8-voice mono PROM (`Namco15xx`), and 8-voice stereo RAM with noise mode (`Cus30`) |
| [`forge-opl`](crates/forge-opl) | Yamaha OPL FM sound family (`YM3526` OPL, `YM3812` OPL2, `Y8950` MSX-AUDIO with Delta-T ADPCM, and `YMF262` OPL3 with 18 channels, 4-op pairs, 8 waveforms, and stereo panning) |
| [`forge-ym2612`](crates/forge-ym2612) | Yamaha YM2612 / YM3438 (OPN2) 6-channel, 4-operator stereo FM synthesizer with Ch 3 special mode, Ch 6 8-bit DAC override, SSG-EG, LFO AM/PM, timers A/B, and selectable ladder DAC |
| [`forge-ymz280b`](crates/forge-ymz280b) | Yamaha YMZ280B (PCMD8) 8-channel 4-bit Yamaha ADPCM and 8/16-bit linear PCM stereo synthesizer with pitch interpolation, looping, and IRQ status |
| [`forge-msm5205`](crates/forge-msm5205) | OKI MSM5205 / MSM6585 3-bit and 4-bit ADPCM speech synthesizer with 49-step quantizer, prescaler divider selection, and `VCK` strobe edge indicator |
| [`forge-msm5232`](crates/forge-msm5232) | OKI MSM5232 eight-voice tone generator: four octave outputs a group, 17-bit noise, capacitor envelopes |
| [`forge-upd7759`](crates/forge-upd7759) | NEC uPD7759 ADPCM speech and sample synthesizer supporting standalone ROM phrase scripts and slave CPU FIFO/`DRQ` streaming |
| [`forge-segapcm`](crates/forge-segapcm) | SegaPCM (`315-5218`) 16-channel 8-bit stereo PCM synthesizer with configurable ROM bank mapping, delta phase accumulators, and loop control |
| [`forge-rf5c68`](crates/forge-rf5c68) | Ricoh RF5C68 / RF5C164 8-channel stereo PCM synthesizer with 64 KiB internal wave RAM, sign-magnitude decoding, `0xFF` loop markers, and per-channel envelope/pan |
| [`forge-hc55516`](crates/forge-hc55516) | Harris HC55516 / Motorola MC3417 CVSD 1-bit delta speech synthesizer with 3/4-bit overload detector and leaky syllabic/integrator filters |
| [`forge-mcs51`](crates/forge-mcs51) | Intel MCS-51 (`8031` / `8051` / `8751` / `8052`) and Dallas DS5002FP 8-bit MCU with full 255-opcode ISA, bit-addressable RAM/SFRs, 4 register banks, Timers 0/1/2, 2-level priority interrupts, and Ports P0-P3 |
| [`forge-m6805`](crates/forge-m6805) | Motorola HMOS MC6805 / MC68705 (`P2`/`P3`/`R3`/`U3`) 8-bit MCU with full bit-manipulation ISA, internal RAM, Ports A-D + DDRs, prescaled timer/IRQ, and `INT`/`SWI` |
| [`forge-upd7810`](crates/forge-upd7810) | NEC uPD7810 / uPD78C10 8-bit MCU with both register sets, the 16-bit `EA`, skips, two 8-bit timers, the timer/event counter, A/D converter, serial interface and eleven interrupt sources; waits are passed at once |
| [`forge-s2650`](crates/forge-s2650) | Signetics 2650 / 2650A 8-bit CPU with 13-bit page-wrapped addressing, 15-bit memory space, banked registers, 8-level return stack, `PSU`/`PSL`, `DAR`, Sense/Flag I/O, and vectored interrupts |
| [`forge-tms9900`](crates/forge-tms9900) | TI TMS9980A and TMS9995: the TMS9900 family on 8-bit buses, with its registers in RAM, the CRU and the interrupts |
| [`forge-t11`](crates/forge-t11) | DEC T-11 (DCT11), the PDP-11 on one chip: the whole instruction set, four coded interrupt lines, trace trap, and times by addressing mode |
| [`forge-tms32010`](crates/forge-tms32010) | Texas Instruments TMS32010 and TMS320C15, 16-bit signal processors: the whole instruction set, the interrupt, the BIO pin and the ports |
| [`forge-tms320c3x`](crates/forge-tms320c3x) | Texas Instruments TMS320C31, the 32-bit floating-point signal processor: integer, float and parallel instructions, repeated blocks, delayed branches, circular addresses, interrupts, its RAM and a boot loader |
| [`forge-tms5220`](crates/forge-tms5220) | Texas Instruments TMS5220, TMS5220C and TMS5110A speech synthesizers, fed through their FIFO or from a serial speech ROM |
| [`forge-hd38880`](crates/forge-hd38880) | Hitachi HD38880 PARCOR speech synthesizer, from the format found in two machines' speech ROMs; its coefficient tables are estimates |
| [`forge-ng-video`](crates/forge-ng-video) | SNK Neo Geo LSPC / LSPC2 video processor, palette RAM, and generated L0 shrink table, lifted from ngemu |
| [`forge-ng-bios`](crates/forge-ng-bios) | open-source built-in Neo Geo MVS/AES and CD BIOS, SFIX font, and SM1 Z80 sound driver replacements, lifted from ngemu |
| [`forge-v30`](crates/forge-v30) | NEC V20 / V30 / V33 / V25 / V30MZ 16-bit CPU family (Intel 80186 + NEC `0x0F` bit/BCD/bitfield/`BRKEM`, `REPC`/`REPNC`, `FPO1`/`FPO2`, 8080 mode hook), lifted from wsemu; the V20, V30 and V33 count clocks as MAME does, with its prefetch queue and `REP` that stops at the end of a run; an Intel 8088, 8086 and 80186 of its own, with prefetch queues of 4 and 6 bytes, and the 80186's timers, DMA and interrupt controller |
| [`forge-huc6280`](crates/forge-huc6280) | Hudson Soft HuC6280 CPU (65C02 superset, 8-bank MPR MMU, 7-bit timer, IRQ controller) and built-in 6-channel wavetable/DDA/noise PSG, lifted from pcemu |
| [`forge-huc6270`](crates/forge-huc6270) | Hudson Soft HuC6270 video display controller and HuC6260 colour encoder, with the VRAM's size the machine's, lifted from pcemu. cabemu's Battle Rangers uses it |
| [`forge-hd6309`](crates/forge-hd6309) | Hitachi HD6309 (native + 6809 emulation mode, E/F/W/Q/V/MD registers, `TFM`, `MULD`/`DIVD`/`DIVQ`, bit/inter-register ops) and Konami `052001` custom CPU mode |
| [`forge-deco16`](crates/forge-deco16) | Data East DECO16 encrypted 6502 CPU with opcode/operand/data fetch separation, configurable decryptors, `VBL`, Rockwell bit ops, and custom I/O traps |
| [`forge-tlcs90`](crates/forge-tlcs90) | Toshiba TLCS-90 (`TMP90840`/`841`/`844`) 8-bit CPU/MCU with full prefixed ISA, `MUL`/`DIV`, 4x 8-bit timers, 16-bit timer, watchdog, IRQ controller, and I/O ports |
| [`forge-pic16c5x`](crates/forge-pic16c5x) | Microchip PIC16C54/55/56/57/58 12-bit baseline RISC MCU (33 instructions, 2-level stack, banked RAM, `TMR0`/prescaler/WDT, Ports A-C with `TRIS`) |
| [`forge-ics2115`](crates/forge-ics2115) | ICS2115 WaveFront 32-voice stereo wavetable synthesizer (PCM8/PCM16/u-law, ping-pong looping, log volume ramp, dual timers with IRQ) |
| [`forge-pgm-bios`](crates/forge-pgm-bios) | clean-room 128 KiB IGS PGM Motorola 68000 HLE BIOS ROM generator with hardware init, region/calendar defaults, and exception/IRQ trampolines |
| [`forge-konami-snd`](crates/forge-konami-snd) | Konami custom arcade sound ASIC library (`K007232`, `K053260`, `K054539` with reverb + timer IRQ, `K051649` SCC, and `K005289`) |
| [`forge-irem-ga20`](crates/forge-irem-ga20) | Irem GA20 4-channel 8-bit unsigned PCM sample player (`256 - rate` divider, `0x00` terminator auto-stop, status readback, anti-aliased resampling) |
| [`forge-x1-010`](crates/forge-x1-010) | Seta / Allumer X1-010 16-channel stereo wavetable and PCM synthesizer with 8 KiB internal register/envelope/waveform RAM |
| [`forge-vlm5030`](crates/forge-vlm5030) | Sanyo VLM5030 speech synthesizer: its frames, speed and pitch pins, phrase table and ten-stage lattice, with the chip's tables measured from its output |
| [`forge-votrax`](crates/forge-votrax) | Votrax SC-01 speech synthesizer: 64 phonemes as formant filters fed with pulses and hiss, measured from outside, so that no ROM of the chip is needed |
| [`forge-s14001a`](crates/forge-s14001a) | TSI S14001A speech synthesizer: Mozer's compressed waveforms from a ROM, sample for sample |
| [`forge-rp2a03`](crates/forge-rp2a03) | the sound generators of Ricoh's RP2A03 for a board that has one beside its main CPU, computed only where the output changes; its CPU is `forge-6502`'s |
| [`forge-eeprom`](crates/forge-eeprom) | serial EEPROMs that cartridges keep saves in: the 24C02 and X24C01 (two wires) and the 93C66 (Microwire), from the makers' data sheets. No published emulator uses them yet |
| [`forge-wd33c93`](crates/forge-wd33c93) | Western Digital WD33C93A SCSI bus interface controller as an initiator, from its public data sheet: its registers, Select-And-Transfer, Select and Transfer Info, programmed I/O through the Data register, and its SCSI Status codes. The targets are the board's, behind `ScsiBus`. cabemu's CPS-3 uses it |
| [`forge-menu`](crates/forge-menu) | the menu overlay, which is xbemu's dot for dot (`tools/menu-parity.sh`): settings, savestates, button mapping, how the game is played (a page of what each control does in it, when the core gives them), reset and quit, and a line for messages and the frame rate. Its rows are data, and it has no clock, window or files. No text is drawn outside its place: what does not fit is cut, with `..`, and the chosen row's text scrolls sideways, as the app tells the menu how much time passed. It also has a `List` to pick from, in the same look, for a front end's games. `cargo run -p forge-menu --example pages -- FOLDER` draws its pages |
| [`forge-gpu-picture`](crates/forge-gpu-picture) | a Vulkan renderer's pictures, shown from where they are, with no copy by the CPU: a ring of Android's hardware buffers, with fences both ways, or of macOS's `IOSurface`s through MoltenVK. A renderer records one copy into it on the GPU, and `forge_app::gpu_picture` shows it, in the core's own app and in a front end |
| [`forge-jit-memory`](crates/forge-jit-memory) | memory for a recompiler's code: written at one address and run at another (a memfd mapped twice on Linux and Android, `MAP_JIT` on macOS), with the caches synced over new code. xbemu's and n64emu's recompilers use it |
| [`forge-sweep`](crates/forge-sweep) | the whole lab of a stepped console: `sweep`, `summary` and `pack`, as the harness calls them, `vouch`, which notes what somebody saw, and `identify`, which helps to make the list of games. `play` starts a game in the emulator's app for a person, and keeps what the app recorded of the session as the release's run; `played` notes how far the person says it got, which the record has to back up, and only then is it packed. `play --control SOCKET` opens the app's control socket, so that the harness can close the game for the person (`quit`), as closing its window does; `list` names the person's games that the lab runs (title, release, file), so that they can be shown how far theirs got and pick those that are not in game yet. Each release's Linux build has the lab beside the app (`release/build-linux.sh`), so that a person plays a build that was published, as the harness's `play` does. An emulator gives it that list, what identifies a game, and its core, with its savestates: from one state, it measures whether different buttons change the picture. A file that cannot be read says nothing about its game: it is left out, and has no result. A file or folder whose name has `[BIOS]` or `(Enhancement Chip)` is never opened. Beside each run's record it keeps the core's notes, which are never published: what the core says that it found (`Machine::notes`, such as a cartridge's board, and whether somebody should look at it) and a hash of the console's state every second; `notes` lists them. `steady` checks that a core does the same each time from power on and from its own state. A console whose Start is only a pause button says so (`Machine::start_button`), and a run never presses it. nesemu's lab has the same in it, and does not use this yet |
| [`forge-libretro`](crates/forge-libretro) | libretro both ways, one adapter for every core ([libretro, an adapter](https://github.com/emuforge/harness/blob/main/guides/frontends.md#libretro-an-adapter)). **A core of ours as a libretro core:** an emulator's `apps/<name>-libretro` crate is one line, `forge_libretro::export!(CORE)`, and its library has libretro's functions over the core's `Console`: its picture as `XRGB8888`, turned where it is and lent, "the same as before" as a duplicate, its sound in batches, the RetroPad by position onto the standard pad and the core's default mapping, its settings as core options, its states, and its saves as the app keeps them, in the front end's save folder. `<emulator> --install-libretro DIR` (forge-app's `libretro`) puts the library and its `.info` there. **A libretro core played as one of ours** (`host`): a front end finds `*_libretro` libraries and their `.info`, and each is a `Core` that forge-app plays like ours (`Opens::Loaded`), on the CPU. `forge-libretro-check LIBRARY GAME` plays any libretro core without a window and checks its frames, a state, and loading it again, twice. libretro's types are from `libretro.h` (MIT, The RetroArch team), whose notice is in `src/sys.rs` |
| [`forge-firmware`](crates/forge-firmware) | watches a console's own program (a BIOS, a boot ROM, a chip's firmware), from a dump of the developer's own console, where it meets the game: at each call from the game, the same call runs with our replacement from the same state, and what crosses the boundary is compared (registers, return, the memories that the emulator names, time). Following a call with only our registers, then our memories, in the original's state tells what changes the game. No instruction inside the original is logged and none of its bytes are shown. An emulator implements `Watched` in its developer program behind a `firmware` feature that is off by default. The harness has the [rules](https://github.com/emuforge/harness/blob/main/guides/firmware.md). cvemu uses it |
| [`forge-bench`](crates/forge-bench) | compares a port with its base on a person's own games: memory after each frame, pictures, sound and speed. The harness has the [playbook](https://github.com/emuforge/harness/blob/main/guides/playbooks/compare-with-base.md) |
| [`forge-chipbox`](crates/forge-chipbox) | plays a log of register writes through one of forge's sound chips, for `tools/chipbox.py`. To have another chip measured, give it a line in `chip` |
| [`forge-docs`](crates/forge-docs) | an emulator's documentation, from the Markdown in its `docs`: the overview on its first page, the pages (`architecture.md` and `hw` have to be there), the contents and what a search looks in. The site makes its pages with it, and `forge-docs check REPOSITORY` checks them in the emulator's own checks. `cargo install --locked --git https://github.com/emuforge/forge forge-docs` installs it |
| [`release/`](release) | Linux packages (an AppImage and a tarball, for glibc 2.28 and newer): `build-linux.sh` builds them in a container, and `check-linux.sh` starts them on bare systems. What is packaged has no debug information: `split-debug.sh` strips each program and library and keeps its DWARF (and a split DWARF package, `.dwp`) in a file of its own, which `build-linux.sh` packs into `target/release-linux*/debug/<prefix>-<arch>-linux-<libc>-debug.tar.xz`, beside `dist` and not published; unpacked beside the program, a debugger finds it. The AppImage is zstd in 1 MiB blocks (`gensquashfs`). `build-android.sh` builds the Android app (arm64), with the SDK's parts at the versions it names, signed with emuforge's key for apps installed by hand. `build-macos.sh` builds the macOS app on a Mac, for macOS 12 and later: `<id>.app` in a zip, for Apple silicon, or universal with `ARCHS="arm64 x86_64"`, signed ad hoc and not notarized, with the keys of `packaging/apple/Info-keys.plist` in its `Info.plist`, and the iOS app's, where the app has that file, plus a standalone libretro zip when the emulator has one. `build-windows.sh` builds the Windows portable app and standalone libretro zip on Windows (`x86_64`, `arm64`, or both), statically linked against the MSVC CRT (`+crt-static`) with an embedded icon and verified in-box DLL imports, and keeps the PDBs in `target/release-windows/debug/<arch>`. CI runs the same scripts, and keeps the debug files as the run's `debug-*` artifacts (14 days, 90 for a version tag). What they fetch is tried again when it fails ([`retry.sh`](release/retry.sh)), and nothing else is |
| [`tools/android-apk.sh`](tools/android-apk.sh) | an emulator's app for Android, as one APK: its library in forge's activity ([`tools/android/ForgeActivity.java`](tools/android/ForgeActivity.java), NativeActivity with the system's file picker, which opens a picked file read only), with its icon. With `ANDROID_ROOM=1` it has the camera ([`RoomCamera.java`](tools/android/RoomCamera.java), Camera2) and the microphone for a room with other people. [`tools/android-icon.sh`](tools/android-icon.sh) makes the icon from the emulator's logo |
| [`tools/android-ab.py`](tools/android-ab.py) | times builds of an emulator's Android app against each other on a phone over adb, in alternating rounds started from a cool phone: frames a second (from forge-app's DEBUG line), each thread's CPU time, and one thread's instructions and cycles a frame, which vary far less than times (an APK made with `ANDROID_PROFILEABLE=1`). It needs only Python and adb |
| [`tools/builds.py`](tools/builds.py) | compares two builds of an emulator's core frame by frame (memory, picture, sound and state), checks states that are loaded in the middle, times builds on one CPU (`times`, able to throw away runs that other work disturbed), and runs whole-library parallel A/B performance sweeps (`sweep`, alternating OLD/NEW per game, checking final RAM hashes and ranking slowdowns and speedups). It uses the emulator's own developer program and needs only Python (and, for `times --quiet`, Linux). The harness has the [playbook](https://github.com/emuforge/harness/blob/main/guides/playbooks/optimize.md) |
| [`tools/pictures.py`](tools/pictures.py) | takes pictures of many games, also without any buttons, and says which show only plain pictures or stand still. It compares the pictures of two builds, and puts them on sheets to look at. It uses the emulator's own developer program and the lists of `builds.py`, and needs only Python |
| [`tools/chipbox.py`](tools/chipbox.py) | plays the same register writes into a sound chip in MAME, inside a game that has it, and into forge's, and says how loud each is, the gain between them and how far apart they are sample by sample. MAME is a closed box: the tool writes from its Lua and listens to its recording, and no source of a chip is read. Its tests are JSON files of writes and of samples made for the purpose (`crates/forge-chipbox/tests`). The host game is the person's. It needs Python, Cargo and MAME |
| [`tools/firmware.py`](tools/firmware.py) | runs an emulator's `compare` (forge-firmware) over a list of games as `builds.py cases` makes it, and ranks the console program's routines by how many games our replacement changes, beside an earlier run's. It refuses to write its reports inside a repository, and needs only Python |
| [`tools/drive.py`](tools/drive.py) | runs an app on a hidden screen, presses keys, clicks, and takes pictures. It needs Xvfb, ImageMagick, and the X11 and XTest libraries |
| [`tools/announce.py`](tools/announce.py) | reads a finished CI run or a database's pull request, writes its report, and tells Discord. Reading needs only Python and `gh`, so `announce.py build REPOSITORY RUN OUT` shows on any machine what would be sent. `python3 -m unittest discover -s tools` tests it |

An emulator uses the crates at one commit (`rev`). What knows no console and the
next emulator will need is made here, and not in an emulator's own repository.

| Workflow | What |
|---|---|
| `database-check.yml` | checks a database; for pull requests, with no rights |
| `database-media.yml` | publishes the pictures a database shows |
| `emulator.yml` | an emulator's checks: each part of its `tools/check.sh` as a step of its own, and licenses and advisories as a job. It makes no documentation, as the site does |
| `emulator-release.yml` | an emulator's Linux, Android, WebAssembly, macOS (universal by default, or single-arch with optional MoltenVK) and Windows (`x86_64`, `arm64`, or both) release packages and libretro cores, published as a pre-release for each commit to main |
| `build-report.yml` | after an emulator's CI: its report on the release, and a message in Discord, also when the build failed |
| `database-announce.yml` | a message in Discord for a new pull request to a database, after its first check, with how that went. It runs after the database's Check (`workflow_run`), as GitHub does not let a public repository use `pull_request_target` without a policy for it. It has a secret, so it never checks out the pull request |

The repositories' own short workflows call them.

The CPU cores (`forge-z80`, `forge-m68000`, `forge-6502`, `forge-m6809`, `forge-hd6309`,
`forge-huc6280`, `forge-v30`, `forge-mcs51`) are generic over their `Bus`, so a machine's memory
is inlined into the CPU: each bus gets its own copy of the core. Their development switch
`dyn-bus` runs the core on `&mut dyn Bus` instead, built once for all buses, which an emulator
with many boards rebuilds far quicker. The results are the same and it is slower, so it is off
by default and in no published or measured build.

## Rules

- Everything here knows no console. What does belongs to an adapter.
- Files come from strangers. Every field is bounded, an unknown one is
  refused, and none has room for a path, a user's name or free text.
- **What a batch found is never edited,** and published ones stay readable: a change to
  a format takes a new version (`SCHEMA`, or `BATCH_SCHEMA` for batches), and the old one is still read.
  When published batches lack something that the new version needs, forge gets a command that
  adds it. It changes nothing that was found, its tests show that, and what it adds is
  something that anyone can check.
- **A batch says when it was made** (`date` and `time`, in UTC), and only that puts batches in
  order. Their names do not, as a commit has no order. Those that were upgraded from version 1 with
  `forge upgrade DIR BATCH HH:MM:SS` have the time when their release was published. **When two of one day
  cannot be put in order, the database is refused,** as the site would otherwise guess which is newer. `forge
  check` says which one is the newest: look at it before it is sent.
- A result claims no more than its evidence. A title **responds** when a measurement proves that its
  controls change the picture, and is **in game** when an agent or a person also saw that it was the
  game. It is **playable** when it was run to its end: by a movie whose ending an agent or a person saw
  (with the movie's authors, license and link in the result), or by a person who played it through.
  **A person who played it is the proof that its controls work:** their session (`Who::Person`, and
  vouched for by them) responds, is in game or is playable as they say, and the record of the session
  that the app kept backs it up (`forge-sweep`'s `played`).
- `data::BLOCKED` names titles that are never run and of which nothing is
  published. It is only for content that is unlawful or harmful to show.
  A title for adults has `"pictures": false` in `titles.json`.
- **What is known to be wrong with a title** is in its `known` in `titles.json`, and the site shows it: a list of
  `{"problem": "garbled", "release": "usa-1a2b3c4d"}`, in order. A problem is one of `no-picture`,
  `garbled`, `stops`, `crashes` and `no-sound` (`data::Problem`), as there is no room for text. Without a
  release, all of them have it. Somebody has to have seen it in the newest build, and it is taken out when it
  is fixed. It does not change a result.
- **The results come first, and pictures are a bonus.** At most two pictures of
  each release are packed and shown, from the middle of its run (`data::chosen`).
  The site has one lossy WebP of each, at most 480 wide (`tools/media.sh`): about
  9 KB for an Xbox picture. Results never need pictures, and do not wait for
  them. The packs in releases stay, so the pictures can be made again.
- No game data, savestates or logs, anywhere.
- `unsafe` is used only in `forge-bench`'s `retro.rs` and in `forge-libretro`, for libretro's C interface,
  in `forge-app`'s `video.rs`, for OpenGL, and `video_metal.rs` and `ui_metal.rs`, for Metal on macOS, and in a test of `forge-app` that counts what a frame
  allocates.

## License

**MPL-2.0** (`COPYING`), from the commit that says so here. Earlier commits are GPL-3.0-or-later, and stay
that. It is copyleft for each file, so that a core under any license that allows it can use forge, and
what is changed in forge's own files stays open. Emulators under the GPL can use it too: it has
no "Incompatible With Secondary Licenses" notice.

**Code ported from another emulator is named here,** and nothing under the GPL or LGPL can be put here.
`forge-v30`'s clock counts and prefetch queue for the V20, V30 and V33 (`crates/forge-v30/src/nec_timing.rs`)
are ported from MAME's NEC core, which is BSD-3-Clause (Bryan McPhail): its notice is kept in that file.
Some of it was first written for xbemu, nesemu or mdemu, as their own code and not from the projects that they
are ported from: the encoding of savestates, the menu, and the app. The menu's font is in the public
domain (`crates/forge-menu/src/font.rs`). `forge-libretro` has libretro's types and numbers, written from
`libretro.h`, which is MIT (The RetroArch team): its notice is kept in `crates/forge-libretro/src/sys.rs`.
`forge-stream` includes codec-string parsing (`codecs`), `_ping,1`/`_pong,<n>` RTT handling,
Media Foundation decoder retry/hardening, and the `selkies-wt` WebTransport framing/FEC client
(`native::wt`) ported from [`selkies-project/selkies`](https://github.com/selkies-project/selkies)
(`ee2d3e7ae` / `c5e0fac39` / `b069c6306`, MPL-2.0, by the Selkies project's authors).
Crates that forge uses keep their own licenses.

Before code moves here from an emulator, find out where each part is from. What was ported stays with its
emulator.
