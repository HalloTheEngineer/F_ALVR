<p align="center"> <img width="500" src="resources/ALVR-Grey.svg"/> </p>

# ALVR - Beat Saber fork

ALVR (Air Light VR) streams SteamVR from a PC to a standalone headset over Wi-Fi. This fork
targets one game: **Beat Saber**, on a **Quest 3**, from a **Windows PC**. Everything that does
not help Beat Saber is removed, and the parts that decide how a ranked attempt feels are the
parts that get tuned: controller prediction, input polling, pipeline depth, encode and decode
latency.

Based on [ALVR](https://github.com/alvr-org/ALVR) main. Not affiliated with alvr-org.

## What is different from upstream

**Kept**

- The Windows streamer, dashboard and SteamVR driver, including AMF/NVENC/VPL encoders.
- The Linux capture path (Vulkan layer and compositor wrapper), so Linux can still stream,
  though it is not what this fork is tuned for.
- Quest client, OpenXR, foveated encoding, client-side foveation.

**Removed** - because Beat Saber does not use them, and every removed path is one less thing
to break: passthrough, microphone, hand tracking and gestures, face and eye tracking, body
tracking / VMC / multimodal, finger tracking, client-side post-processing and upscaling,
dynamic color correction, HMD tracker proxy, the legacy C client API, macOS support.

**Added**

- A **Beat Saber** tab in the dashboard, replacing the full settings tree with the settings
  that actually matter (see below).
- Prediction work: quadratic prediction with measured velocities, live
  `max_prediction_ms`, `input_poll_divisor`, `steamvr_pipeline_frames` and sample
  interpolation, plus an optional saber-resistance haptic cue.
- **tools/tuner**: automatic settings tuning from your own replays, no manual protocol.
  See [tools/tuner/GUIDE.md](tools/tuner/GUIDE.md).
- Release builds for the streamer and a stripped, signed client APK in CI.

## Compatibility

|          Headset           |                       This fork                       |
| :------------------------: | :---------------------------------------------------: |
|          Quest 3           | what it is built and tested for                       |
| Quest 1/2/3S/Pro, Pico 4   | not tested in this fork                               |
| Vision Pro, YVR, Focus, XR | not maintained in this fork                           |

| PC OS         | Support                                         |
| :------------ | :---------------------------------------------- |
| Windows 10/11 | supported and tuned                             |
| Linux         | builds and streams, untested by this fork       |
| macOS         | removed                                         |

GPU: NVIDIA with NVENC, AMD with AMF/VCE, or Intel with VPL, latest drivers. On laptops with a
hybrid GPU, force the dedicated GPU for ALVR and SteamVR.

## Requirements

- Quest 3 with the ALVR client from this repository.
- Windows 10/11 PC with a hardware encoder.
- SteamVR and Beat Saber (PC, Steam).
- 5 GHz Wi-Fi (Wi-Fi 6 preferred) with the PC on Ethernet, or a routed USB connection.
- Optional: BeatLeader, required for automatic tuning.

## Install

This fork has no published releases; builds come from CI.

1. **Streamer**: open the latest **Build artifacts** run in the Actions tab of this
   repository, download `alvr_streamer_windows.zip`, unzip it and run
   `ALVR Dashboard.exe`.
2. In the **Installation** tab: register the ALVR driver and add the firewall rules.
3. **Client**: from the same run download the **Android APK** artifact and install it on the
   headset (`adb install -r alvr_client_android.apk`, or SideQuest). It is a release build
   signed with the keystore in this repository, so newer builds install over older ones.
4. Start SteamVR from the dashboard, put the headset on, and accept the trust prompt on the
   PC.

Detailed steps: [installation guide](wiki/Installation-guide.md).

## The Beat Saber tab

The upstream settings tab is replaced by the **Beat Saber** tab: frame rate, codec, bitrate,
resolution, encoder presets, buffering depth, foveation, performance level, prediction and
polling, controller offsets and haptics, and the connection options that matter for latency. The latency knobs (prediction, polling, pipeline depth) apply live; the
rest take effect when the stream restarts, which the control says next to the value.

Everything else still exists in `session.json`; it is just not exposed in the UI. The
profiles in [tools/profiles](tools/profiles) can write any setting through the same HTTP API
the dashboard uses.

A measured starting point is [tools/profiles/ranked.json](tools/profiles/ranked.json): native
resolution, 120 Hz, 100 Mbps, pipeline depth 1.0, SustainedHigh, prediction 65 ms, poll divisor
6. The tuner exists to move the last two from there.

## Automatic tuning

[tools/tuner](tools/tuner) watches the replays BeatLeader already writes, tags every song with
the settings that were active, and changes one live setting at a time with a randomised,
auditable protocol. It only ever touches prediction, poll divisor and pipeline frames; anything
that needs a restart is reported instead.

Start with [the step-by-step guide](tools/tuner/GUIDE.md).

## Troubleshooting

- [Troubleshooting](wiki/Troubleshooting.md), and [Linux troubleshooting](wiki/Linux-Troubleshooting.md).
- Recommendation details: [Information and Recommendations](wiki/Information-and-Recommendations.md).
- Settings removed by this fork do not appear anywhere: no passthrough, microphone, hand,
  face, eye or body tracking settings, and no upscaling or color-correction options.

## Uninstall

In the dashboard's **Installation** tab press **Remove firewall rules**, unregister the driver,
close ALVR and delete the folder. Uninstall the client APK from the headset.

## Build from source

Follow [Building From Source](wiki/Building-From-Source.md). In short, from the repository root:

    cargo xtask prepare-deps --platform windows
    cargo xtask build-streamer --release
    cargo xtask build-client --release      # needs the Android NDK

The same commands run in CI on every push to main; the tuner is a separate workspace
(`cargo test --manifest-path tools/tuner/Cargo.toml`).

## License and privacy

ALVR is licensed under the [MIT License](LICENSE). This fork keeps that license and adds no
telemetry: it collects nothing and sends nothing anywhere.
