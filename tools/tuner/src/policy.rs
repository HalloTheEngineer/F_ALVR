use crate::ledger::{ArmLabel, Candidate, Observation, Promotion, Rejection, State};
use crate::util::{Rng, mean, values_equal};
use anyhow::Result;
use chrono::Local;
use serde_json::{Value, json};
use std::collections::HashMap;

/// How a setting reaches the client. Only live settings are ever changed automatically: the
/// others restart the stream or SteamVR, which must not happen in the middle of a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KnobClass {
    Live,
    Reconnect,
}

#[derive(Debug, Clone)]
pub struct Knob {
    pub id: &'static str,
    pub path: Vec<&'static str>,
    pub values: Vec<Value>,
    pub class: KnobClass,
}

pub fn live_knobs() -> Vec<Knob> {
    vec![
        Knob {
            id: "max_prediction_ms",
            path: vec!["headset", "max_prediction_ms"],
            // 65 is the ranked baseline. Steps are deliberately small.
            values: vec![json!(50), json!(65), json!(80), json!(100)],
            class: KnobClass::Live,
        },
        Knob {
            id: "input_poll_divisor",
            path: vec!["headset", "controllers", "content", "input_poll_divisor"],
            values: vec![json!(3), json!(4), json!(6)],
            class: KnobClass::Live,
        },
        Knob {
            id: "steamvr_pipeline_frames",
            path: vec![
                "headset",
                "controllers",
                "content",
                "steamvr_pipeline_frames",
            ],
            values: vec![json!(1.0), json!(1.2), json!(1.5)],
            class: KnobClass::Live,
        },
    ]
}

/// Settings that need a reconnect or a SteamVR restart. Reported as next-session candidates,
/// never applied by the loop.
pub fn reconnect_knobs() -> Vec<Knob> {
    vec![
        Knob {
            id: "prediction_mode",
            path: vec!["headset", "controllers", "prediction_mode", "variant"],
            values: vec![json!("Linear"), json!("Quadratic")],
            class: KnobClass::Reconnect,
        },
        Knob {
            id: "sample_interpolation",
            path: vec!["headset", "controllers", "content", "sample_interpolation"],
            values: vec![json!(true), json!(false)],
            class: KnobClass::Reconnect,
        },
        Knob {
            id: "minimum_idr_interval_ms",
            path: vec!["connection", "minimum_idr_interval_ms"],
            values: vec![json!(100), json!(300), json!(500)],
            class: KnobClass::Reconnect,
        },
    ]
}

#[derive(Debug, Clone)]
pub struct PolicyOptions {
    pub explore_rate: f64,
    pub min_songs_per_arm: usize,
    pub max_challenger_songs: usize,
    pub noise_floor: f64,
}

impl Default for PolicyOptions {
    fn default() -> Self {
        Self {
            explore_rate: 0.25,
            min_songs_per_arm: 8,
            max_challenger_songs: 24,
            noise_floor: 0.01,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Arm {
    Champion,
    Challenger { knob: String, value: Value },
}

impl Arm {
    pub fn label(&self) -> ArmLabel {
        match self {
            Self::Champion => ArmLabel::Champion,
            Self::Challenger { .. } => ArmLabel::Challenger,
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Self::Champion => "champion".into(),
            Self::Challenger { knob, value } => format!("challenger {knob}={value}"),
        }
    }
}

#[derive(Debug)]
pub enum Outcome {
    None,
    Promoted(Promotion),
    Rejected(Rejection),
}

pub struct Policy {
    pub state: State,
    pub knobs: Vec<Knob>,
    pub options: PolicyOptions,
    rng: Rng,
}

impl Policy {
    pub fn new(state: State, knobs: Vec<Knob>, options: PolicyOptions, rng: Rng) -> Self {
        Self {
            state,
            knobs,
            options,
            rng,
        }
    }

    /// Aligns the persisted champion with what is actually active. The active value always wins:
    /// if the user reverted a setting between sessions, the promotion history for that knob is
    /// discarded rather than fighting reality. Returns the adopted changes for logging.
    pub fn adopt_settings(&mut self, settings: &Value) -> Result<Vec<String>> {
        let mut adopted = Vec::new();
        for knob in &self.knobs {
            let Some(current) = crate::util::get_path(settings, &knob.path).cloned() else {
                anyhow::bail!("{} is missing from the session settings", knob.id);
            };
            if !self.state.baseline.contains_key(knob.id) {
                self.state.baseline.insert(knob.id.into(), current.clone());
            }

            match self.state.champion.get(knob.id).cloned() {
                None => {
                    self.state.champion.insert(knob.id.into(), current);
                }
                Some(champion) if !values_equal(&champion, &current) => {
                    self.state.champion.insert(knob.id.into(), current.clone());
                    let prefix = format!("{}=", knob.id);
                    self.state
                        .decided
                        .retain(|decided| !decided.starts_with(&prefix));
                    if self
                        .state
                        .candidate
                        .as_ref()
                        .is_some_and(|c| c.knob == knob.id)
                    {
                        self.state.candidate = None;
                        self.state.evidence.clear();
                    }
                    adopted.push(format!("{}: {champion} -> {current}", knob.id));
                }
                Some(_) => {}
            }

            let champion = self.state.champion[knob.id].clone();
            self.state.last_applied.insert(knob.id.into(), champion);
        }

        Ok(adopted)
    }

    /// Orders the knobs to test, most promising first. Unknown ids keep their relative order
    /// at the end.
    pub fn reorder(&mut self, priority: &[&str]) {
        self.knobs.sort_by_key(|knob| {
            priority
                .iter()
                .position(|id| *id == knob.id)
                .unwrap_or(usize::MAX)
        });
    }

    pub fn champion_value(&self, knob: &str) -> Option<&Value> {
        self.state.champion.get(knob)
    }

    fn ensure_candidate(&mut self) -> bool {
        if self.state.candidate.is_some() {
            return true;
        }

        for knob in &self.knobs {
            let champion = self.state.champion.get(knob.id).cloned();
            for value in &knob.values {
                let decided = format!("{}={}", knob.id, value);
                if self.state.decided.contains(&decided) {
                    continue;
                }
                if champion.as_ref().is_some_and(|c| values_equal(c, value)) {
                    continue;
                }
                self.state.candidate = Some(Candidate {
                    knob: knob.id.into(),
                    value: value.clone(),
                    started_at: Local::now(),
                });
                // Evidence only makes sense within one candidate epoch.
                self.state.evidence.clear();
                return true;
            }
        }

        false
    }

    pub fn candidate(&self) -> Option<&Candidate> {
        self.state.candidate.as_ref()
    }

    /// Chooses the arm for the next song. Never returns the challenger twice in a row.
    pub fn arm_for_next(&mut self) -> Arm {
        if self.state.frozen {
            self.state.last_arm = Some(ArmLabel::Champion);
            return Arm::Champion;
        }

        let previous_was_challenger = self.state.last_arm == Some(ArmLabel::Challenger);
        if !previous_was_challenger
            && self.rng.next_f64() < self.options.explore_rate
            && self.ensure_candidate()
        {
            let candidate = self.state.candidate.clone().expect("candidate exists");
            let arm = Arm::Challenger {
                knob: candidate.knob,
                value: candidate.value,
            };
            self.state.last_arm = Some(arm.label());
            return arm;
        }

        self.state.last_arm = Some(ArmLabel::Champion);
        Arm::Champion
    }

    /// The settings to write for an arm. The champion arm writes every managed knob, so switching
    /// back is explicit instead of assuming the value survived.
    pub fn pairs_for(&self, arm: &Arm) -> Vec<(Vec<String>, Value)> {
        match arm {
            Arm::Champion => self
                .knobs
                .iter()
                .filter_map(|knob| {
                    let value = self.state.champion.get(knob.id)?;
                    Some((
                        knob.path.iter().map(|s| s.to_string()).collect(),
                        value.clone(),
                    ))
                })
                .collect(),
            Arm::Challenger { knob, value } => self
                .knobs
                .iter()
                .find(|k| k.id == knob)
                .map(|k| {
                    vec![(
                        k.path.iter().map(|s| s.to_string()).collect(),
                        value.clone(),
                    )]
                })
                .unwrap_or_default(),
        }
    }

    pub fn observe(&mut self, arm: &Arm, map: &str, reward: f64) {
        let (label, knob, value) = match arm {
            Arm::Champion => (ArmLabel::Champion, String::new(), Value::Null),
            Arm::Challenger { knob, value } => (ArmLabel::Challenger, knob.clone(), value.clone()),
        };
        self.state.evidence.push(Observation {
            arm: label,
            knob,
            value,
            map: map.into(),
            reward,
            at: Local::now(),
        });
        if self.state.evidence.len() > 400 {
            self.state.evidence.drain(..100);
        }
    }

    /// Decides the current candidate once there is enough evidence.
    pub fn evaluate(&mut self) -> Outcome {
        let Some(candidate) = self.state.candidate.clone() else {
            return Outcome::None;
        };

        let challenger: Vec<Observation> = self
            .state
            .evidence
            .iter()
            .filter(|o| o.arm == ArmLabel::Challenger && o.knob == candidate.knob)
            .cloned()
            .collect();
        let champion: Vec<Observation> = self
            .state
            .evidence
            .iter()
            .filter(|o| o.arm == ArmLabel::Champion)
            .cloned()
            .collect();

        if challenger.len() < self.options.min_songs_per_arm
            || champion.len() < self.options.min_songs_per_arm
        {
            return Outcome::None;
        }

        let (effect, p_value) = stratified_test(&challenger, &champion, &mut self.rng, 4000);
        let threshold = self.options.noise_floor.max(0.01);

        if p_value <= 0.02 && effect > threshold {
            let promotion = self.promote(&candidate, effect, challenger.len());
            return Outcome::Promoted(promotion);
        }

        if p_value <= 0.02 && effect < -threshold {
            let rejection = self.reject(&candidate, effect, challenger.len(), "challenger lost");
            return Outcome::Rejected(rejection);
        }

        if challenger.len() >= self.options.max_challenger_songs {
            let rejection = self.reject(
                &candidate,
                effect,
                challenger.len(),
                "inconclusive after the sample cap",
            );
            return Outcome::Rejected(rejection);
        }

        Outcome::None
    }

    fn promote(&mut self, candidate: &Candidate, effect: f64, songs: usize) -> Promotion {
        let from = self
            .state
            .champion
            .get(&candidate.knob)
            .cloned()
            .unwrap_or(Value::Null);
        self.state
            .champion
            .insert(candidate.knob.clone(), candidate.value.clone());
        self.state
            .last_applied
            .insert(candidate.knob.clone(), candidate.value.clone());
        self.state
            .decided
            .push(format!("{}={}", candidate.knob, candidate.value));
        self.state.candidate = None;
        self.state.evidence.clear();

        let promotion = Promotion {
            at: Local::now(),
            knob: candidate.knob.clone(),
            from,
            to: candidate.value.clone(),
            effect,
            songs,
        };
        self.state.promotions.push(promotion.clone());
        promotion
    }

    fn reject(
        &mut self,
        candidate: &Candidate,
        effect: f64,
        songs: usize,
        reason: &str,
    ) -> Rejection {
        self.state
            .decided
            .push(format!("{}={}", candidate.knob, candidate.value));
        self.state.candidate = None;
        self.state.evidence.clear();

        let rejection = Rejection {
            at: Local::now(),
            knob: candidate.knob.clone(),
            value: candidate.value.clone(),
            effect,
            songs,
            reason: reason.into(),
        };
        self.state.rejections.push(rejection.clone());
        rejection
    }
}

/// Compares the reward of the challenger against the champion with a permutation test.
///
/// When both arms contain the same maps, the labels are shuffled within each map, so the
/// difficulty mix is identical in both arms. That keeps the test honest when the player grinds
/// one map and then switches. Returns (effect, p-value).
fn stratified_test(
    challenger: &[Observation],
    champion: &[Observation],
    rng: &mut Rng,
    iterations: usize,
) -> (f64, f64) {
    let mut ch_by_map: HashMap<&str, Vec<f64>> = HashMap::new();
    let mut cp_by_map: HashMap<&str, Vec<f64>> = HashMap::new();
    for observation in challenger {
        ch_by_map
            .entry(observation.map.as_str())
            .or_default()
            .push(observation.reward);
    }
    for observation in champion {
        cp_by_map
            .entry(observation.map.as_str())
            .or_default()
            .push(observation.reward);
    }

    let common: Vec<&str> = ch_by_map
        .keys()
        .filter(|map| cp_by_map.contains_key(**map))
        .copied()
        .collect();

    if common.len() < 2 {
        // Pooled test when the player never repeated a map across arms.
        let ch: Vec<f64> = challenger.iter().map(|o| o.reward).collect();
        let cp: Vec<f64> = champion.iter().map(|o| o.reward).collect();
        let observed = mean(&ch) - mean(&cp);
        let mut count = 0;
        for _ in 0..iterations {
            let mut pooled: Vec<f64> = ch.iter().chain(cp.iter()).copied().collect();
            shuffle(&mut pooled, rng);
            let perm_ch = mean(&pooled[..ch.len()]);
            let perm_cp = mean(&pooled[ch.len()..]);
            if (perm_ch - perm_cp).abs() >= observed.abs() {
                count += 1;
            }
        }
        return (observed, (count as f64 + 1.0) / (iterations as f64 + 1.0));
    }

    let weight = |map: &str| -> f64 { (ch_by_map[map].len() + cp_by_map[map].len()) as f64 };

    let observed = {
        let mut weighted = 0.0;
        let mut total = 0.0;
        for map in &common {
            let diff = mean(&ch_by_map[*map]) - mean(&cp_by_map[*map]);
            weighted += diff * weight(map);
            total += weight(map);
        }
        weighted / total
    };

    let mut count = 0;
    for _ in 0..iterations {
        let mut weighted = 0.0;
        let mut total = 0.0;
        for map in &common {
            let ch = &ch_by_map[*map];
            let cp = &cp_by_map[*map];
            let mut pooled: Vec<f64> = ch.iter().chain(cp.iter()).copied().collect();
            shuffle(&mut pooled, rng);
            let perm_ch = mean(&pooled[..ch.len()]);
            let perm_cp = mean(&pooled[ch.len()..]);
            weighted += (perm_ch - perm_cp) * weight(map);
            total += weight(map);
        }
        let perm = weighted / total;
        if perm.abs() >= observed.abs() {
            count += 1;
        }
    }

    (observed, (count as f64 + 1.0) / (iterations as f64 + 1.0))
}

fn shuffle(values: &mut [f64], rng: &mut Rng) {
    for i in (1..values.len()).rev() {
        let j = rng.below(i + 1);
        values.swap(i, j);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_policy(seed: u64, explore_rate: f64, min_songs: usize, cap: usize) -> Policy {
        Policy::new(
            State::default(),
            live_knobs(),
            PolicyOptions {
                explore_rate,
                min_songs_per_arm: min_songs,
                max_challenger_songs: cap,
                noise_floor: 0.01,
            },
            Rng::new(seed),
        )
    }

    #[test]
    fn promotion_detects_a_real_difference() {
        let mut policy = test_policy(7, 0.5, 6, 40);
        // Give the policy a starting champion so the first candidate is a real alternative.
        policy
            .adopt_settings(&json!({
                "headset": {"max_prediction_ms": 65, "controllers": {"content": {"input_poll_divisor": 6.0, "steamvr_pipeline_frames": 1.0}}},
                "connection": {"minimum_idr_interval_ms": 100}
            }))
            .unwrap();

        let mut promoted = None;
        for index in 0..400 {
            let arm = policy.arm_for_next();
            let reward = match &arm {
                Arm::Champion => 0.50,
                Arm::Challenger { .. } => 0.60,
            } + ((index % 5) as f64) * 0.002;
            policy.observe(&arm, if index % 2 == 0 { "a" } else { "b" }, reward);
            if let Outcome::Promoted(promotion) = policy.evaluate() {
                promoted = Some(promotion);
                break;
            }
        }

        let promotion = promoted.expect("challenger should be promoted");
        assert!(promotion.effect > 0.05);
    }

    #[test]
    fn null_candidate_is_not_promoted() {
        let mut policy = test_policy(3, 0.5, 5, 12);
        policy
            .adopt_settings(&json!({
                "headset": {"max_prediction_ms": 65, "controllers": {"content": {"input_poll_divisor": 6.0, "steamvr_pipeline_frames": 1.0}}},
                "connection": {"minimum_idr_interval_ms": 100}
            }))
            .unwrap();

        let mut promotions = 0;
        for index in 0..600 {
            let arm = policy.arm_for_next();
            let reward = 0.5 + ((index * 37 % 11) as f64 - 5.0) * 0.004;
            policy.observe(&arm, "map", reward);
            if let Outcome::Promoted(_) = policy.evaluate() {
                promotions += 1;
            }
        }
        assert_eq!(promotions, 0);
    }

    #[test]
    fn challenger_never_repeats_back_to_back() {
        let mut policy = test_policy(11, 1.0, 100, 100);
        let mut previous = None;
        for _ in 0..50 {
            let arm = policy.arm_for_next();
            assert!(
                !(previous == Some(ArmLabel::Challenger) && arm.label() == ArmLabel::Challenger)
            );
            previous = Some(arm.label());
        }
    }
}
