mod alvr;
mod config;
mod events;
mod ledger;
mod live;
mod playstyle;
mod policy;
mod replay;
mod report;
mod sim;
mod util;

use alvr::Alvr;
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Duration as ChronoDuration, Local};
use config::Config;
use events::{AlvrEvent, LatencyHistory, Timeline};
use ledger::{ArmLabel, LEDGER_VERSION, Ledger, SongRow, State};
use live::{LevelState, LiveEvent};
use policy::{Arm, Outcome, Policy, PolicyOptions, live_knobs, reconnect_knobs};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};
use util::{Rng, values_equal};

const STATE_FILE: &str = "state.json";
const LEDGER_FILE: &str = "ledger.jsonl";
const FREEZE_FILE: &str = "FROZEN";

fn main() {
    if let Err(error) = run() {
        eprintln!("error: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args = Args::parse(std::env::args().skip(1))?;

    match args.command.as_str() {
        "run" => cmd_run(&args),
        "report" => cmd_report(&args),
        "status" => cmd_status(&args),
        "freeze" => cmd_set_freeze(&args, true),
        "unfreeze" => cmd_set_freeze(&args, false),
        "simulate" => cmd_simulate(&args),
        other => bail!(
            "unknown command '{other}'; expected run, report, status, freeze, unfreeze or simulate"
        ),
    }
}

struct Args {
    command: String,
    config: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    apply: bool,
    alvr_config: Option<PathBuf>,
    replay_dir: Option<PathBuf>,
    songs: usize,
    seed: u64,
    explore: Option<f64>,
}

impl Args {
    fn parse(args: impl Iterator<Item = String>) -> Result<Self> {
        let mut parsed = Self {
            command: "run".into(),
            config: None,
            data_dir: None,
            apply: false,
            alvr_config: None,
            replay_dir: None,
            songs: 400,
            seed: 42,
            explore: None,
        };
        let mut args = args.peekable();
        let mut first = true;

        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--config" => parsed.config = Some(next_value(&mut args, "--config")?.into()),
                "--data-dir" => parsed.data_dir = Some(next_value(&mut args, "--data-dir")?.into()),
                "--alvr-config" => {
                    parsed.alvr_config = Some(next_value(&mut args, "--alvr-config")?.into())
                }
                "--replay-dir" => {
                    parsed.replay_dir = Some(next_value(&mut args, "--replay-dir")?.into())
                }
                "--songs" => parsed.songs = next_value(&mut args, "--songs")?.parse()?,
                "--seed" => parsed.seed = next_value(&mut args, "--seed")?.parse()?,
                "--explore" => parsed.explore = Some(next_value(&mut args, "--explore")?.parse()?),
                "--apply" => parsed.apply = true,
                "--dry-run" => parsed.apply = false,
                "-h" | "--help" => {
                    print_help();
                    std::process::exit(0);
                }
                other if first && !other.starts_with('-') => parsed.command = other.into(),
                other => bail!("unknown argument '{other}' (try --help)"),
            }
            first = false;
        }

        Ok(parsed)
    }
}

fn next_value(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<String> {
    args.next()
        .with_context(|| format!("{flag} expects a value"))
}

fn print_help() {
    println!(
        "alvr_tuner - automatic Beat Saber settings tuning for this ALVR fork\n\
         \n\
         Commands:\n\
           run        watch replays and ALVR events, tune settings between songs (default)\n\
           report     write report.md and recommended.json from the ledger\n\
           status     print the champion, the active candidate and the last songs\n\
           freeze     stop applying settings until 'unfreeze'\n\
           unfreeze   resume applying settings\n\
           simulate   run the policy against a synthetic player (no game needed)\n\
         \n\
         Flags:\n\
           --config <path>       tuner.json (default: next to the executable, else the cwd)\n\
           --data-dir <path>     ledger and state directory (default: runs/ next to the config)\n\
           --alvr-config <path>  ALVR session.json (default: discovered)\n\
           --replay-dir <path>   BeatLeader replay folder (default: discovered)\n\
           --apply               really write settings (default: dry run)\n\
           --explore <rate>      challenger probability per song (default 0.25)\n\
           --songs <n>           songs for 'simulate' (default 400)\n\
           --seed <n>            seed for 'simulate' (default 42)\n"
    );
}

fn load_config(args: &Args) -> Result<Config> {
    let mut config = Config::load(args.config.as_deref(), args.data_dir.clone())?;
    if args.apply {
        config.apply = true;
    }
    if let Some(explore) = args.explore {
        config.explore_rate = explore.clamp(0.0, 0.5);
    }
    if let Some(dir) = &args.replay_dir {
        config.replay_dir = Some(dir.clone());
    }
    if let Some(path) = &args.alvr_config {
        config.alvr_config = Some(path.clone());
    }
    Ok(config)
}

fn policy_options(config: &Config) -> PolicyOptions {
    PolicyOptions {
        explore_rate: config.explore_rate,
        min_songs_per_arm: config.min_songs_per_arm,
        max_challenger_songs: config.max_challenger_songs,
        noise_floor: config.noise_floor,
    }
}

fn cmd_run(args: &Args) -> Result<()> {
    let config = load_config(args)?;
    let alvr = Alvr::discover(config.alvr_config.as_deref())?;
    alvr.ping()?;
    println!(
        "ALVR dashboard on port {} ({}) - {}",
        alvr.port(),
        alvr.config_path().display(),
        if config.apply {
            "APPLYING settings"
        } else {
            "dry run (pass --apply to write settings)"
        }
    );

    let replay_dir = config
        .replay_dir
        .clone()
        .or_else(config::discover_replay_dir)
        .context("replay directory not found: pass --replay-dir or set BEAT_SABER_DIR")?;
    println!("watching replays in {}", replay_dir.display());

    // The plugin writes UserData/ALVRTuner/state.json, a sibling of the BeatLeader folder.
    let plugin_state = config.plugin_state.clone().or_else(|| {
        replay_dir
            .parent()
            .and_then(|beatleader| beatleader.parent())
            .map(|user_data| user_data.join("ALVRTuner/state.json"))
    });
    println!("data directory {}", config.data_dir.display());
    if let Some(path) = args.config.as_deref() {
        println!("config {}", path.display());
    }

    std::fs::create_dir_all(&config.data_dir)?;
    let mut ledger = Ledger::open(config.data_dir.join(LEDGER_FILE))?;
    let state = State::load(&config.data_dir.join(STATE_FILE))?;

    let settings = alvr.settings()?;
    let mut policy = Policy::new(
        state,
        live_knobs(),
        policy_options(&config),
        Rng::from_clock(),
    );
    for change in policy.adopt_settings(&settings)? {
        println!("adopted the active value: {change}");
    }

    // Pick the first knob from how the player is actually losing points.
    let playstyle = playstyle::analyse(ledger.rows());
    policy.reorder(&playstyle.priority);
    println!(
        "playstyle: {} songs, p95 timing {:.0} ms, {:.1}% direction errors; order {}",
        playstyle.songs,
        playstyle.p95_time_dev_ms,
        playstyle.direction_error_rate * 100.0,
        playstyle.priority.join(" -> ")
    );
    policy.state.save(&config.data_dir.join(STATE_FILE))?;

    // Do not re-ingest songs that were already recorded, and ignore everything that predates
    // this run.
    let mut seen: HashSet<PathBuf> = ledger
        .rows()
        .iter()
        .map(|row| row.play.replay_path.clone())
        .collect();
    for path in list_replays(&replay_dir) {
        seen.insert(path);
    }

    let (alvr_sender, alvr_receiver) = channel();
    events::spawn_listener(alvr.events_url(), alvr_sender);

    let (live_sender, live_receiver) = channel();
    if let Some(url) = &config.bsdatapuller_url {
        live::spawn_listener(url.clone(), live_sender);
    }

    let mut timeline = Timeline::new();
    timeline.push(Local::now(), settings);
    let mut latency = LatencyHistory::default();
    let mut level_state = LevelState::Unknown;
    let mut last_scan = Instant::now()
        .checked_sub(Duration::from_secs(10))
        .unwrap_or_else(Instant::now);

    println!("listening for songs; press Ctrl+C to stop");

    loop {
        // 1. ALVR events. The timeout lets the loop also poll the replay directory.
        loop {
            match alvr_receiver.recv_timeout(Duration::from_millis(100)) {
                Ok(AlvrEvent::Session { at, settings }) => timeline.push(at, settings),
                Ok(AlvrEvent::Graph { at, sample }) => latency.push(at, sample),
                Ok(AlvrEvent::Connected) => println!("[{}] connected to ALVR", now()),
                Ok(AlvrEvent::Disconnected(reason)) => {
                    println!("[{}] ALVR disconnected: {reason}", now())
                }
                Err(_) => break,
            }
        }

        while let Ok(event) = live_receiver.try_recv() {
            match event {
                LiveEvent::State(state) => level_state = state,
                LiveEvent::Connected => println!("[{}] BSDataPuller connected", now()),
                LiveEvent::Disconnected => level_state = LevelState::Unknown,
            }
        }

        sync_freeze_file(&config, &mut policy, &alvr);

        if let Some(path) = &plugin_state
            && let Some(state) = live::read_plugin_state(path)
        {
            level_state = state;
        }

        // 2. New replays.
        if last_scan.elapsed() >= Duration::from_secs(1) {
            last_scan = Instant::now();
            for path in list_replays(&replay_dir) {
                if !seen.insert(path.clone()) {
                    continue;
                }

                match replay::parse_replay(&path) {
                    Ok(play) => {
                        let row = classify(&play, &timeline, &latency, &mut policy);
                        let usable = row.usable();
                        println!(
                            "[{}] {} {} {}: {:.1}% proxy, {} misses, p95 {:.1} ms, reward {:+.3} ({} {})",
                            now(),
                            play.song_name,
                            play.difficulty,
                            play.mode,
                            play.accuracy_proxy() * 100.0,
                            play.missed,
                            play.cuts.time_dev_p95_abs_ms,
                            row.reward,
                            row.arm.as_str(),
                            if usable { "counted" } else { "excluded" }
                        );

                        if usable {
                            let observation_arm = match row.arm {
                                ArmLabel::Champion => Arm::Champion,
                                ArmLabel::Challenger => Arm::Challenger {
                                    knob: row.knob.clone().unwrap_or_default(),
                                    value: row.value.clone().unwrap_or(serde_json::Value::Null),
                                },
                                _ => continue,
                            };
                            policy.observe(&observation_arm, &play.map_id(), row.reward);
                        }

                        ledger.append(row)?;

                        match policy.evaluate() {
                            Outcome::Promoted(promotion) => println!(
                                "[{}] PROMOTED {}: {} -> {} (effect {:+.3} over {} songs)",
                                now(),
                                promotion.knob,
                                promotion.from,
                                promotion.to,
                                promotion.effect,
                                promotion.songs
                            ),
                            Outcome::Rejected(rejection) => println!(
                                "[{}] rejected {}={} ({}, effect {:+.3})",
                                now(),
                                rejection.knob,
                                rejection.value,
                                rejection.reason,
                                rejection.effect
                            ),
                            Outcome::None => {}
                        }

                        // 3. Arm the next song while the player is still on the results screen.
                        arm_next(&config, &alvr, &mut policy, play.finished_at, level_state)?;

                        if policy.state.frozen {
                            let _ = std::fs::write(
                                config.data_dir.join(FREEZE_FILE),
                                b"frozen by the tuner\n",
                            );
                        }
                        policy.state.save(&config.data_dir.join(STATE_FILE))?;
                    }
                    Err(error) => println!("[{}] skipping {}: {error:#}", now(), path.display()),
                }
            }
        }
    }
}

/// The FROZEN file is the daemon's switch: present means do not write settings. Deleting it
/// resumes the loop and accepts whatever is active as the new champion, which is what the user
/// means by unfreezing after a manual change.
fn sync_freeze_file(config: &Config, policy: &mut Policy, alvr: &Alvr) {
    let path = config.data_dir.join(FREEZE_FILE);
    if path.exists() {
        if !policy.state.frozen {
            policy.state.freeze("frozen by the FROZEN file");
        }
    } else if policy.state.frozen {
        policy.state.frozen = false;
        policy.state.freeze_reason = None;
        if let Ok(settings) = alvr.settings() {
            for change in policy.adopt_settings(&settings).unwrap_or_default() {
                println!("[{}] unfrozen, adopted the active value: {change}", now());
            }
        }
        println!("[{}] unfrozen", now());
    }
}

/// Attributes a song to the settings that were active while it was played. This is deliberately
/// derived from the settings timeline, not from what the tuner thinks it did.
fn classify(
    play: &replay::SongPlay,
    timeline: &Timeline,
    latency: &LatencyHistory,
    policy: &mut Policy,
) -> SongRow {
    let mut excluded = false;
    let mut reason: Option<String> = None;

    let settings = timeline.at(play.started_at);
    let (arm, knob, value, fingerprint) = match settings {
        None => {
            excluded = true;
            reason = Some("no settings timeline".into());
            (ArmLabel::Unknown, None, None, String::new())
        }
        Some(settings) => {
            let fingerprint = ledger::fingerprint(
                settings,
                &policy.knobs.iter().map(|knob| knob.id).collect::<Vec<_>>(),
            );

            let candidate = policy.candidate().cloned();
            let mut all_champion = true;
            let mut non_candidate_ok = true;
            let mut candidate_ok = candidate.is_some();
            for knob in &policy.knobs {
                let active = util::get_path(settings, &knob.path);
                let champion_match = active
                    .zip(policy.champion_value(knob.id))
                    .is_some_and(|(a, c)| values_equal(a, c));
                if !champion_match {
                    all_champion = false;
                }
                match &candidate {
                    Some(candidate) if candidate.knob == knob.id => {
                        candidate_ok = active.is_some_and(|a| values_equal(a, &candidate.value));
                    }
                    _ => {
                        if !champion_match {
                            non_candidate_ok = false;
                        }
                    }
                }
            }

            if all_champion {
                (ArmLabel::Champion, None, None, fingerprint)
            } else if candidate_ok && non_candidate_ok {
                let candidate = candidate.expect("checked");
                (
                    ArmLabel::Challenger,
                    Some(candidate.knob),
                    Some(candidate.value),
                    fingerprint,
                )
            } else {
                excluded = true;
                reason = Some("settings do not match the tuner".into());
                if !policy.state.frozen {
                    policy
                        .state
                        .freeze("a managed setting changed outside the tuner; unfreeze to resume");
                }
                (ArmLabel::External, None, None, fingerprint)
            }
        }
    };

    if play.failed {
        excluded = true;
        reason.get_or_insert_with(|| "failed run".into());
    }
    if play.pauses > 0 {
        excluded = true;
        reason.get_or_insert_with(|| "paused".into());
    }
    if play.notes < 20 {
        excluded = true;
        reason.get_or_insert_with(|| "too few notes".into());
    }
    if let Some(modifiers) = gameplay_modifiers(&play.modifiers) {
        excluded = true;
        reason.get_or_insert_with(|| format!("modifiers: {}", modifiers.join(",")));
    }

    let mut reward = play.reward();
    if !reward.is_finite() {
        reward = 0.0;
        excluded = true;
        reason.get_or_insert_with(|| "invalid reward".into());
    }

    SongRow {
        version: LEDGER_VERSION,
        play: play.clone(),
        arm,
        knob,
        value,
        settings_fingerprint: fingerprint,
        latency: latency.summary(play.started_at, play.finished_at),
        reward,
        excluded,
        exclude_reason: reason,
        recorded_at: Local::now(),
    }
}

/// Replays record every modifier in one string. Only modifiers that change the gameplay are
/// disqualifying: a cosmetic or practice-only flag must not throw away a usable song.
fn gameplay_modifiers(modifiers: &str) -> Option<Vec<String>> {
    const GAMEPLAY: [&str; 13] = [
        "NF",
        "NO_FAILS",
        "NOFAIL",
        "ONE_LIFE",
        "FOUR_LIVES",
        "NO_ARROWS",
        "GHOST",
        "DISAPPEARING_ARROWS",
        "SUPER_FAST",
        "FASTER_SONG",
        "SLOWER_SONG",
        "NO_OBSTACLES",
        "SMALL_NOTES",
    ];

    let found: Vec<String> = modifiers
        .split(',')
        .map(|part| part.trim().to_uppercase())
        .filter(|part| !part.is_empty() && part != "0")
        .filter(|part| GAMEPLAY.iter().any(|modifier| part.contains(modifier)))
        .collect();

    (!found.is_empty()).then_some(found)
}

fn arm_next(
    config: &Config,
    alvr: &Alvr,
    policy: &mut Policy,
    finished_at: DateTime<Local>,
    level_state: LevelState,
) -> Result<()> {
    if policy.state.frozen {
        return Ok(());
    }
    if level_state == LevelState::InLevel {
        println!("[{}] still in a level, not changing settings", now());
        return Ok(());
    }
    let elapsed = Local::now().signed_duration_since(finished_at);
    if elapsed > ChronoDuration::seconds(config.apply_window_s as i64) {
        println!(
            "[{}] away from the results screen for {} s, not changing settings",
            now(),
            elapsed.num_seconds()
        );
        return Ok(());
    }

    let arm = policy.arm_for_next();
    let pairs = policy.pairs_for(&arm);
    if pairs.is_empty() {
        return Ok(());
    }

    if config.apply {
        alvr.apply_and_verify(&pairs)?;
        for (path, value) in &pairs {
            for knob in &policy.knobs {
                let knob_path: Vec<String> = knob.path.iter().map(|s| s.to_string()).collect();
                if knob_path == *path {
                    policy
                        .state
                        .last_applied
                        .insert(knob.id.into(), value.clone());
                }
            }
        }
        println!("[{}] applied {}", now(), arm.describe());
    } else {
        let description: Vec<String> = pairs
            .iter()
            .map(|(path, value)| format!("{}={}", path.join("."), value))
            .collect();
        println!(
            "[{}] dry run: would apply {} ({})",
            now(),
            arm.describe(),
            description.join(", ")
        );
    }

    Ok(())
}

fn cmd_report(args: &Args) -> Result<()> {
    let config = load_config(args)?;
    let ledger = Ledger::open(config.data_dir.join(LEDGER_FILE))?;
    let state = State::load(&config.data_dir.join(STATE_FILE))?;
    let mut knobs = live_knobs();
    knobs.extend(reconnect_knobs());
    let report = report::build(&ledger, &state, &policy_options(&config), &knobs);
    report::write(&report, &config.data_dir)?;
    println!("{}", report.markdown);
    println!(
        "wrote {} and {}",
        config.data_dir.join("report.md").display(),
        config.data_dir.join("recommended.json").display()
    );
    Ok(())
}

fn cmd_status(args: &Args) -> Result<()> {
    let config = load_config(args)?;
    let state = State::load(&config.data_dir.join(STATE_FILE))?;
    let ledger = Ledger::open(config.data_dir.join(LEDGER_FILE))?;

    println!(
        "frozen: {}{}",
        state.frozen,
        state
            .freeze_reason
            .as_deref()
            .map(|reason| format!(" ({reason})"))
            .unwrap_or_default()
    );
    for (knob, value) in &state.champion {
        let baseline = state.baseline.get(knob).cloned().unwrap_or_default();
        println!("champion {knob}: {value} (baseline {baseline})");
    }
    match &state.candidate {
        Some(candidate) => println!(
            "testing {}={} since {}",
            candidate.knob,
            candidate.value,
            candidate.started_at.format("%H:%M")
        ),
        None => println!("no candidate active"),
    }
    println!(
        "promotions {} / rejections {} / songs {}",
        state.promotions.len(),
        state.rejections.len(),
        ledger.rows().len()
    );
    for row in ledger.rows().iter().rev().take(5) {
        println!(
            "  {} {} {} {} reward {:+.3} p95 {:.1} ms",
            row.recorded_at.format("%m-%d %H:%M"),
            row.play.song_name,
            row.play.difficulty,
            row.arm.as_str(),
            row.reward,
            row.play.cuts.time_dev_p95_abs_ms
        );
    }
    Ok(())
}

fn cmd_set_freeze(args: &Args, frozen: bool) -> Result<()> {
    let config = load_config(args)?;
    std::fs::create_dir_all(&config.data_dir)?;
    let path = config.data_dir.join(FREEZE_FILE);
    if frozen {
        std::fs::write(&path, b"frozen\n")?;
        let mut state = State::load(&config.data_dir.join(STATE_FILE))?;
        state.freeze("frozen from the command line");
        state.save(&config.data_dir.join(STATE_FILE))?;
        println!("frozen: the loop will not change settings until 'unfreeze'");
    } else {
        let _ = std::fs::remove_file(&path);
        let mut state = State::load(&config.data_dir.join(STATE_FILE))?;
        state.frozen = false;
        state.freeze_reason = None;
        state.save(&config.data_dir.join(STATE_FILE))?;
        println!("unfrozen");
    }
    Ok(())
}

fn cmd_simulate(args: &Args) -> Result<()> {
    let simulation = sim::run(args.seed, args.songs, args.explore.unwrap_or(0.4), 0.03);
    println!(
        "simulated {} songs: champion max_prediction_ms = {}",
        simulation.songs, simulation.champion
    );
    for (knob, value, effect) in &simulation.promotions {
        println!("  promoted {knob} -> {value} (effect {effect:+.3})");
    }
    for (knob, value, effect) in &simulation.rejections {
        println!("  rejected {knob}={value} (effect {effect:+.3})");
    }
    if simulation.false_positives > 0 {
        bail!(
            "{} promotions landed away from the true optimum",
            simulation.false_positives
        );
    }
    Ok(())
}

fn list_replays(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    collect_replays(dir, &mut found);
    found.sort();
    found
}

fn collect_replays(dir: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_replays(&path, found);
        } else if path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("bsor"))
        {
            found.push(path);
        }
    }
}

fn now() -> String {
    Local::now().format("%H:%M:%S").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay::CutMetrics;
    use serde_json::json;

    fn play(started_at: DateTime<Local>) -> replay::SongPlay {
        replay::SongPlay {
            replay_path: PathBuf::from("/tmp/replay.bsor"),
            hash: "ABC".into(),
            song_name: "Song".into(),
            difficulty: "Expert".into(),
            mode: "Standard".into(),
            score: 1000,
            modifiers: String::new(),
            finished_at: started_at + ChronoDuration::seconds(120),
            started_at,
            duration_s: 120.0,
            notes: 200,
            good: 195,
            bad: 3,
            missed: 2,
            pauses: 0,
            failed: false,
            cuts: CutMetrics {
                time_dev_p95_abs_ms: 18.0,
                dir_err_rate: 0.01,
                before_mean: 0.9,
                after_mean: 0.9,
                ..Default::default()
            },
        }
    }

    fn settings(prediction: i64, divisor: i64, frames: f64) -> serde_json::Value {
        json!({
            "headset": {
                "max_prediction_ms": prediction,
                "controllers": {
                    "content": {
                        "input_poll_divisor": divisor,
                        "steamvr_pipeline_frames": frames
                    }
                }
            }
        })
    }

    fn policy_with_champion() -> Policy {
        let mut policy = Policy::new(
            State::default(),
            live_knobs(),
            PolicyOptions {
                explore_rate: 1.0,
                min_songs_per_arm: 8,
                max_challenger_songs: 24,
                noise_floor: 0.01,
            },
            Rng::new(1),
        );
        policy.adopt_settings(&settings(65, 6, 1.0)).unwrap();
        policy
    }

    #[test]
    fn attributes_a_champion_song() {
        let mut policy = policy_with_champion();
        let mut timeline = Timeline::new();
        let now = Local::now();
        timeline.push(now - ChronoDuration::seconds(300), settings(65, 6, 1.0));

        let row = classify(
            &play(now),
            &timeline,
            &LatencyHistory::default(),
            &mut policy,
        );
        assert_eq!(row.arm, ArmLabel::Champion);
        assert!(row.usable());
        assert!(!policy.state.frozen);
    }

    #[test]
    fn attributes_the_challenger_value() {
        let mut policy = policy_with_champion();
        // First arm with explore_rate 1.0 is a challenger; settings now carry its value.
        let arm = policy.arm_for_next();
        let Arm::Challenger { knob, value } = arm else {
            panic!("expected a challenger");
        };
        let prediction = if knob == "max_prediction_ms" {
            value.as_i64().unwrap()
        } else {
            65
        };

        let now = Local::now();
        let mut timeline = Timeline::new();
        timeline.push(
            now - ChronoDuration::seconds(300),
            settings(prediction, 6, 1.0),
        );
        // A settings event must exist before the song starts, so push the same values again
        // with an older timestamp for the champion and the challenger at the boundary.
        timeline.push(
            now - ChronoDuration::seconds(60),
            settings(prediction, 6, 1.0),
        );

        let row = classify(
            &play(now),
            &timeline,
            &LatencyHistory::default(),
            &mut policy,
        );
        assert_eq!(row.arm, ArmLabel::Challenger);
        assert_eq!(row.knob.as_deref(), Some(knob.as_str()));
        assert!(row.usable());
    }

    #[test]
    fn external_change_freezes_and_excludes() {
        let mut policy = policy_with_champion();
        let now = Local::now();
        let mut timeline = Timeline::new();
        // The player changed the poll divisor by hand.
        timeline.push(now - ChronoDuration::seconds(60), settings(65, 3, 1.0));

        let row = classify(
            &play(now),
            &timeline,
            &LatencyHistory::default(),
            &mut policy,
        );
        assert_eq!(row.arm, ArmLabel::External);
        assert!(!row.usable());
        assert!(policy.state.frozen);
    }

    #[test]
    fn only_gameplay_modifiers_disqualify_a_song() {
        assert_eq!(gameplay_modifiers(""), None);
        assert_eq!(gameplay_modifiers("0"), None);
        assert_eq!(gameplay_modifiers("NO_HUD,PRO_MODE"), None);
        assert_eq!(
            gameplay_modifiers("NF,NO_HUD"),
            Some(vec!["NF".to_string()])
        );
        assert_eq!(
            gameplay_modifiers("no_fails"),
            Some(vec!["NO_FAILS".to_string()])
        );
    }

    #[test]
    fn failed_or_paused_runs_are_excluded() {
        let mut policy = policy_with_champion();
        let now = Local::now();
        let mut timeline = Timeline::new();
        timeline.push(now - ChronoDuration::seconds(300), settings(65, 6, 1.0));

        let mut paused = play(now);
        paused.pauses = 1;
        let row = classify(&paused, &timeline, &LatencyHistory::default(), &mut policy);
        assert!(!row.usable());

        let mut failed = play(now);
        failed.failed = true;
        let row = classify(&failed, &timeline, &LatencyHistory::default(), &mut policy);
        assert!(!row.usable());
    }
}
