# ALVR Tuner plugin

A ~150 line BSIPA plugin with one job: keep
`<Beat Saber>/UserData/ALVRTuner/state.json` up to date so `tools/tuner` knows whether
a song is loaded.

```json
{ "plugin": "alvr-tuner", "in_level": true, "scene": "Gameplay", "song_time": 42.0, "updated_unix_ms": 1767000000000 }
```

## Why so small

Everything else the tuner needs already exists:

- **Per-note scoring and timing** come from BeatLeader `.bsor` replays (timing error, cut
  direction, swing ratings, misses). A plugin reimplementing that would be a second,
  less maintained copy of BeatLeader.
- **Settings changes** come from ALVR's own API. The plugin deliberately never writes
  settings: one writer, one place to audit and revert.
- **Scoring in ranked play** is ScoreSaber's. The plugin does not read or modify it.

What the plugin adds over BSDataPuller is independence (no third-party mod) and a
contract we control. It uses only Unity's scene API, so game updates are unlikely to
break it.

## Build

Requires the .NET SDK and a BSIPA-modded Beat Saber install:

```powershell
powershell -ExecutionPolicy Bypass -File build.ps1
```

The script finds Beat Saber, builds against `Libs/`, and copies the DLL plus
`manifest.json` into `Plugins/ALVRTuner/`. Unlike ALVR itself this cannot be built in
CI: it needs the game's managed assemblies.

## Safety

- Read-only. No patches, no Harmony, no writes outside `UserData/ALVRTuner`.
- One file write per second, off the gameplay path, wrapped in try/catch.
- Uninstalling it only means the tuner falls back to replay timestamps and (optionally)
  BSDataPuller.
