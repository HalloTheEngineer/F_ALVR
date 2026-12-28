# alvr_tuner

Automatic settings tuning for this ALVR fork, driven by real Beat Saber plays.

The manual runbook (`tools/windows/LATENCY_EXPERIMENTS.txt`) needs a person to time
trials, keep maps comparable and judge results. This tool removes the person from
that loop: it watches the replays the game already writes, tags every song with
the settings that were active while it was played, and changes one live setting
at a time according to a randomisation protocol that can be audited afterwards.

New to this? [GUIDE.md](GUIDE.md) is the step-by-step walkthrough for one machine.

## What it needs

| Source | Why |
|---|---|
| **BeatLeader** (already installed) | writes `.bsor` replays with per-note cut data: timing error, direction error, swing ratings, misses. This is the outcome signal. |
| **ALVR dashboard** (running) | `/api/events` gives the settings timeline and the latency graphs; `/api/session/values` applies settings. |
| **BSDataPuller** (optional) | tells the tuner whether a song is currently loaded, so it never changes settings mid-song. Without it the tuner only writes shortly after a replay appears. |
| **alvr-tuner plugin** (optional) | the same scene signal, from our own plugin (`tools/bsplugin`), when BSDataPuller is not installed. |

ScoreSaber is not read directly: its ranked score of a play is already recorded
by the player's own submission, and BeatLeader's replay carries the same notes.
The tuner never writes anything to the game.

## How a song is attributed

Every song is classified against the **settings timeline**, not against what the
tuner thinks it did:

1. The server emits the whole session config (`EventType::Session`) on every settings change.
2. The replay records when the song ran (`started_at .. finished_at`).
3. The settings in effect at `started_at` decide the arm: champion, challenger, or
   `external` if a managed setting does not match either.

If a managed setting changes outside the tuner, the song is marked `external`,
excluded from the analysis, and the tuner **freezes** until `unfreeze` (so it never
fights a manual choice).

## The protocol

- **Order**: songs are analysed for timing dispersion, direction errors and misses;
  the knob that matches the dominant loss (prediction for loose timing, poll divisor
  for wrong-direction cuts) is tested first.
- **Champion**: the current best-known value, persisted in `state.json`.
- **Challenger**: exactly one knob away from the champion, from a bounded list.
- Per song: the challenger runs with probability `explore_rate` (default 0.25), never
  twice in a row. Everything else is a champion song.
- After `min_songs_per_arm` songs in each arm, a **permutation test** decides:
  rewards are compared deltas within each map, so the map mix cannot bias the result.
  Promote when `p <= 0.02` **and** the effect exceeds the noise floor; reject when the
  challenger clearly loses; drop as inconclusive at the sample cap.
- Decisions, counts and effects are written to `state.json` and repeated in the report.

Reward (`reward_v1`, in `src/replay.rs`):

```
good_rate - miss_rate - 0.5*bad_rate - 0.5*direction_error_rate
         - 0.25*min(p95|time_deviation| / 50 ms, 1) + 0.05*swing_rating
```

Timing error is weighted because it is the only game-side signal that reacts to
input and prediction latency instead of map difficulty.

## Safety rules

- Only **live** settings are ever written: `max_prediction_ms`, `input_poll_divisor`,
  `steamvr_pipeline_frames`. Codec, fps, foveation, prediction mode and IDR interval
  need a stream restart, so they are only listed as next-session candidates.
- Writes happen only after a song ends, within `apply_window_s` seconds, and never
  while BSDataPuller / the plugin reports "in level".
- Every write is verified by re-reading `session.json`; a mismatch aborts the trial.
- A manual change to a managed setting freezes the tuner.
- `tuner freeze` (or the `FROZEN` file) stops all writes without stopping the ledger.
- Crash recovery: on start the tuner adopts whatever is *actually* active as the
  champion, so a killed run cannot leave a forgotten challenger in place.

## Usage

Unzip the release artifact (`ALVR tuner (windows-latest)` or the Linux build) anywhere and
run it from that folder:

```powershell
.\alvr_tuner.exe            # dry run: records songs and decides, writes no settings
.\alvr_tuner.exe --apply    # automatic: changes one live setting between songs
.\alvr_tuner.exe status     # champion, active candidate, recent songs
.\alvr_tuner.exe report     # writes runs/report.md and runs/recommended.json
.\alvr_tuner.exe freeze     # stop writing; unfreeze resumes and adopts the active values
```

Paths are resolved at runtime, never baked in at build time, so a downloaded binary
behaves exactly like a cargo build:

- `tuner.json` is looked up next to the executable first, then in the working directory
  (or pass `--config`). A relative `data_dir` inside it resolves against the config file's
  own folder, so the whole folder can be moved to another machine.
- Without a config, output goes to `runs/` in the working directory; `--data-dir` overrides.
- `session.json` is found via `ALVR_CONFIG_DIR`, the working directory or `%APPDATA%\alvr`;
  replays via `BEAT_SABER_DIR` plus the usual Steam library paths. Both can be set in
  `tuner.json` or with `--alvr-config` / `--replay-dir`.

## Output

| File | Content |
|---|---|
| `runs/ledger.jsonl` | one row per song: settings fingerprint, arm, per-note aggregates, latency window, reward |
| `runs/state.json` | champion, baseline, active candidate, decisions, freeze state |
| `runs/report.md` | human-readable summary: arms, decisions, latency, next candidates |
| `runs/recommended.json` | champion diff against the baseline, for `apply.py` or a review |

`runs/` is gitignored.

## Validating without a headset

```bash
cargo test --manifest-path tools/tuner/Cargo.toml   # policy, metrics, ledger, plugin state
cargo run  --manifest-path tools/tuner/Cargo.toml -- simulate --songs 400
```

`simulate` runs the whole policy against a synthetic player whose best value is
known (80 ms). It must find it and must never promote a neutral knob; the unit
tests assert both.

## Limits worth knowing

- The game cannot report absolute end-to-end latency. Gameplay data tells you which
  configuration **feels better**; the ALVR numbers in the same row tell you why.
- Players adapt: a constant bias in timing error is not a latency measurement. Look
  at dispersion, misses and direction errors.
- One session is not enough for a small effect. The report says "inconclusive"
  instead of guessing, and the ledger keeps growing across sessions.
