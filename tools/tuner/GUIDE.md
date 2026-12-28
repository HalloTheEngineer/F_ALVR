# Tuner: step by step

Task-oriented walkthrough for getting the automatic tuner running on the gaming PC.
For how it works and why, see README.md; this file is only the practical sequence.

The tuner changes ALVR settings between songs based on what your replay says about
each play. It never writes anything into Beat Saber, never changes a setting during a
song, and only ever touches three live settings.

---

## 0. What you need

- Windows PC running ALVR (dashboard), SteamVR and Beat Saber, with BeatLeader installed.
- At least one .bsor replay already in Beat Saber/UserData/BeatLeader/Replays.
- The tuner binary (step 1).
- Optional: BSDataPuller (already installed is fine) or the tuner plugin (step 4), so
  the tuner knows precisely when a song is loaded.

You do not need Rust, Python or a compiler on the gaming PC if you download the
release binary.

---

## 1. Get the binary

From the fork on GitHub: Actions -> "Build artifacts" -> the newest run on main ->
Artifacts -> **ALVR tuner (windows-latest)**.

Unzip it into a folder of its own, for example C:\alvr-tuner. You should have:

    alvr_tuner.exe
    README.md
    tuner.example.json
    alvr_tuner.pdb        (only useful for crash dumps, can be deleted)

The executable is unsigned, so Windows SmartScreen asks once; "More info" -> "Run
anyway" is expected.

Alternative: build it yourself with cargo from tools/tuner (cargo build --release).

---

## 2. First start (dry run)

Open PowerShell in the folder and run:

    cd C:\alvr-tuner
    .\alvr_tuner.exe

Expected output, in this order:

    ALVR dashboard on port 8082 (C:\...\session.json) - dry run (pass --apply to write settings)
    watching replays in C:\...\BeatLeader\Replays
    data directory C:\alvr-tuner\runs
    playstyle: 0 songs, p95 timing 0 ms, 0.0% direction errors; order max_prediction_ms -> ...
    listening for songs; press Ctrl+C to stop

If the first line says "session.json not found", start the ALVR dashboard or run the
tuner from the ALVR streamer folder. If it says "replay directory not found", create a
tuner.json (see below) or pass --replay-dir.

Leave it running and put the headset on.

---

## 3. Verify: play three songs

Play two or three songs, ideally the same map twice, then return to the menu. After
each song one line appears:

    [21:14:03] Song Expert Standard: 96.2% proxy, 2 misses, p95 18.1 ms, reward +0.63 (champion counted)

"dry run" means nothing was written to ALVR: it is recording what the settings were and
what you scored.

Now check the data, in a second terminal:

    cd C:\alvr-tuner
    .\alvr_tuner.exe status
    .\alvr_tuner.exe report

status should show:

    frozen: false
    champion max_prediction_ms: 65 (baseline 65)
    champion input_poll_divisor: 6 (baseline 6)
    champion steamvr_pipeline_frames: 1.0 (baseline 1.0)
    no candidate active
    promotions 0 / rejections 0 / songs 3

What to check before going further:

- songs in status equals the number you played.
- In runs\ledger.jsonl every line has "arm":"champion" and "excluded":false.
- In runs\report.md the Playstyle section has plausible numbers, and
  "songs recorded" equals "usable for tuning".

If songs are missing, see Troubleshooting. If songs show arm "external", a managed
setting was changed outside the tuner and it froze; status prints the reason.

---

## 4. Optional: the scene plugin

Only needed if BSDataPuller is not installed. It is a read-only mod that writes the
current scene so the tuner can tell when a song is loaded.

On the PC, with the .NET SDK installed:

    cd <repo>\tools\bsplugin
    powershell -ExecutionPolicy Bypass -File build.ps1 -BeatSaberDir "C:\Program Files (x86)\Steam\steamapps\common\Beat Saber"

The script builds the DLL and copies it plus manifest.json into
Plugins\ALVRTuner. Uninstalling it is deleting that folder.

Verify after restarting the game:

    type "<Beat Saber>\UserData\ALVRTuner\state.json"

During a song it contains "in_level": true; in the menu, false. The tuner finds this file
automatically (it is a sibling of the replay folder). It also accepts a tuner.json key
"plugin_state" with an explicit path.

---

## 5. Turn it on

    .\alvr_tuner.exe --apply

From now on, after each song you see either

    [21:22:10] applied champion

or, on roughly one song in four, a challenger:

    [21:25:41] applied challenger max_prediction_ms=80

Rules it follows, without configuration:

- Only one setting differs from the current best value at a time.
- Only these three are changed: max_prediction_ms, input_poll_divisor,
  steamvr_pipeline_frames. Everything else would interrupt the stream, so it is only
  suggested in the report.
- Never twice in a row as a challenger.
- Only after a song ends, within 25 seconds of the replay appearing, and never while a
  song is loaded.
- Every write is read back and verified; a failed write leaves the previous value and
  aborts the trial.
- If you change one of those three settings yourself, the tuner notices at the next
  song, stops writing, and records why.

Ranked play: a challenger is a real, if small, change (for example prediction 65 -> 80).
If you are pushing a score, freeze first:

    .\alvr_tuner.exe freeze

and unfreeze when you are done:

    .\alvr_tuner.exe unfreeze

Freezing stops all writes but keeps recording songs. Unfreezing adopts whatever is
active as the new champion, so it never fights a deliberate change.

---

## 6. After a session or two

A decision needs about 8 challenger songs and 8 champion songs, which at 25% exploration
means roughly 30-40 songs per knob. The first promotion usually lands in the second
session. Watch for:

    [22:03:55] PROMOTED max_prediction_ms: 65 -> 80 (effect +0.074 over 9 songs)

or the opposite:

    [22:03:55] rejected max_prediction_ms=50 (challenger lost, effect -0.061)

Then:

    .\alvr_tuner.exe status
    .\alvr_tuner.exe report

report.md contains: the champion table against the baseline, every promotion and
rejection with its effect size, per-arm averages, the playstyle summary, the latency
window, and the restart-flagged settings that are worth trying in a separate block
(prediction mode, interpolation, IDR interval).

recommended.json is the same champion in machine-readable form, for review. If you want
to pin a result, copy the values into a tools/profiles profile and apply that.

---

## 7. Reading the report honestly

- reward is scaled roughly -1..1. It weighs hit rate, misses, wrong-direction cuts,
  p95 timing error and swing rating. Only differences between arms matter, not the
  absolute number.
- "inconclusive after the sample cap" means the knob did not show an effect big enough
  to justify more testing; it is usually the right answer.
- Compare per-map numbers, not just the totals, if you grind one map and then switch.
- The latency block (p50/p95, decoder, decoder queue, network) explains a bad arm better
  than the reward does. If the decoder queue jumps during a challenger, the arm was
  probably unlucky on the network, not worse.

---

## 8. Configuration (only if you need it)

Everything above works with no config file. To change something, put tuner.json next to
the executable (a copy ships as tuner.example.json):

    {
      "apply": true,
      "explore_rate": 0.25,
      "min_songs_per_arm": 8,
      "max_challenger_songs": 24,
      "noise_floor": 0.01,
      "apply_window_s": 25,
      "replay_dir": "C:/Program Files (x86)/Steam/steamapps/common/Beat Saber/UserData/BeatLeader/Replays",
      "alvr_config": "C:/path/to/ALVR/session.json",
      "data_dir": "runs"
    }

Relative paths are resolved against the folder containing tuner.json, so the whole
folder can be copied to another machine. Precedence for the data directory is:
--data-dir, then ALVR_TUNER_DATA_DIR, then the config, then runs/ in the working
directory.

Other flags: --config, --alvr-config, --replay-dir, --explore, --dry-run, --help.

---

## 9. Where the data lives, and resetting

    runs\ledger.jsonl        one line per song: settings fingerprint, arm, per-note numbers, latency, reward
    runs\state.json          champion, baseline, active candidate, decisions, freeze state
    runs\report.md           the human summary
    runs\recommended.json    the champion diff
    runs\FROZEN              present means "do not write settings"

Keep the ledger: it grows across sessions and is the evidence behind every decision.
To start over, close the tuner and delete the runs folder; the next start adopts the
current settings as the baseline.

To uninstall: stop it, delete the folder, optionally revert the champion values with
recommended.json (baseline is stored next to it), delete Plugins\ALVRTuner if you
installed the plugin.

---

## 10. Troubleshooting

| What you see | What it means | Fix |
|---|---|---|
| error: session.json not found | it cannot find ALVR's config | start the dashboard, run from the streamer folder, or set alvr_config / --alvr-config |
| error: replay directory not found | Beat Saber is not where it looked | set replay_dir / --replay-dir, or BEAT_SABER_DIR |
| error: ALVR dashboard on port ... | dashboard closed or another port | start the dashboard; the port comes from session.json |
| ALVR disconnected: ... | the streamer restarted | it reconnects on its own; nothing to do |
| songs played but nothing recorded | wrong replay folder, or the replay is not written yet | check the folder, wait a few seconds |
| everything recorded as external | a managed setting was changed by hand | unfreeze adopts the active values |
| "still in a level, not changing settings" | BSDataPuller or the plugin says a song is running | expected; the next song boundary is used |
| "away from the results screen for N s" | you left the results screen before it applied | expected; it waits for the next boundary |
| dry run prints "would apply ..." | apply is off | add --apply or "apply": true |
| it never promotes anything | not enough songs, or the effect is below the noise floor | keep playing; check report.md for the counts |

---

## 11. What it deliberately does not do

- It does not touch Beat Saber scores, inputs or mods. The plugin is read-only, so
  ranked play stays legitimate.
- It does not measure absolute latency; the game cannot report it. It compares
  configurations against each other, and the ALVR numbers explain why.
- It does not change settings that need a restart. Those are recommendations.
- It does not guess: below the number of songs needed for a decision, the report says
  so instead of promoting something.
