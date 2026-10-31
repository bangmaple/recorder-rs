# Game recording benchmark (manual, M-13)

Purpose: measure what a recording costs a running game, and decide `p1` vs `p3` and gfxcapture vs ddagrab.
This is a manual procedure. Nothing in recorder-rs launches a game or runs this benchmark.

## Setup
- Machine: the GTX 1650 desktop, 1920x1080 at 60 Hz, one fixed game scene (same save, same route, 60 s per run).
- Tools: PresentMon 2.x or CapFrameX. Log average fps and 1 % low fps per run. 1 % low is the average fps of the slowest 1 % of frames (PresentMon: from the frame times, `msBetweenPresents`; CapFrameX: its "P1" metric set to the 1 % low average, not the 99th-percentile frame time).
- Overlays off (recorder-rs indicator and camera bubble are never on game recordings; also turn off Steam, Discord and GPU overlays).
- Close other apps. Start each run with the game already loaded and idle for 30 s.

`p1` and `p3` are the NVENC presets of the ffmpeg encoder (`-preset p1` fastest, `-preset p3` fast, slightly better quality).

## Runs (5 each, drop the first, average the other 4)
- A: baseline, recorder-rs closed.
- B: recorder-rs open and idle, not recording.
- C: recording with the default settings (gfxcapture, p1).
- D: recording with ddagrab capture (same encoder settings as C).
- E: recording with the p3 preset (gfxcapture).

## Budget
A recording run (C, D or E) passes when against run A:
- average fps loss is at most 3 %, and
- 1 % low loss is at most 5 %.

## Decisions
- `p1` stays the default when run C passes; if C fails and E passes, switch the default to `p3`; if both fail, report both results and leave the default unchanged.
- gfxcapture stays the default when C passes and D does not beat C by more than 2 % average fps (the difference D minus C in average fps, as a percentage of run A's average fps); otherwise switch to ddagrab.

Record the numbers (fps, 1 % low, per run) in the release notes or ledger.
