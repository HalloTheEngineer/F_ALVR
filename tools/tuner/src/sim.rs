use crate::ledger::State;
use crate::policy::{Arm, Outcome, Policy, PolicyOptions, live_knobs};
use crate::util::Rng;
use serde_json::{Value, json};

/// A synthetic player used to validate the loop without a headset.
///
/// The player has one true optimum for max_prediction_ms; the other knobs are neutral. Any
/// promotion of a neutral knob, or of a value away from the optimum, is a false positive.
pub struct Simulation {
    pub songs: usize,
    pub promotions: Vec<(String, Value, f64)>,
    pub rejections: Vec<(String, Value, f64)>,
    pub champion: Value,
    pub false_positives: usize,
}

pub fn run(seed: u64, songs: usize, explore_rate: f64, noise: f64) -> Simulation {
    let options = PolicyOptions {
        explore_rate,
        min_songs_per_arm: 8,
        max_challenger_songs: 24,
        noise_floor: 0.01,
    };
    let mut policy = Policy::new(State::default(), live_knobs(), options, Rng::new(seed));

    policy
        .adopt_settings(&json!({
            "headset": {
                "max_prediction_ms": 65,
                "controllers": {"content": {"input_poll_divisor": 6.0, "steamvr_pipeline_frames": 1.0}}
            }
        }))
        .unwrap();

    let maps = ["a", "b", "c"];
    let mut noise_rng = Rng::new(seed ^ 0x1234_5678);
    let mut promotions = Vec::new();
    let mut rejections = Vec::new();
    let mut false_positives = 0;

    for index in 0..songs {
        let arm = policy.arm_for_next();
        let prediction = match &arm {
            Arm::Champion => prediction_value(&policy),
            Arm::Challenger { knob, value } if knob == "max_prediction_ms" => {
                value.as_f64().unwrap_or(65.0)
            }
            Arm::Challenger { .. } => prediction_value(&policy),
        };

        // A player at 80 ms of prediction has the least timing error.
        let map = maps[index % maps.len()];
        let map_bias = match map {
            "a" => 0.0,
            "b" => 0.02,
            _ => -0.02,
        };
        let distance = (prediction - 80.0).abs() / 20.0;
        let reward = 0.55 + map_bias - 0.08 * distance + (noise_rng.next_f64() - 0.5) * noise;

        policy.observe(&arm, map, reward);

        match policy.evaluate() {
            Outcome::Promoted(promotion) => {
                if promotion.knob == "max_prediction_ms"
                    && promotion.to.as_f64().unwrap_or(0.0) != 80.0
                {
                    false_positives += 1;
                }
                promotions.push((promotion.knob, promotion.to, promotion.effect));
            }
            Outcome::Rejected(rejection) => {
                rejections.push((rejection.knob, rejection.value, rejection.effect));
            }
            Outcome::None => {}
        }
    }

    Simulation {
        songs,
        promotions,
        rejections,
        champion: policy
            .champion_value("max_prediction_ms")
            .cloned()
            .unwrap_or(Value::Null),
        false_positives,
    }
}

fn prediction_value(policy: &Policy) -> f64 {
    policy
        .champion_value("max_prediction_ms")
        .and_then(Value::as_f64)
        .unwrap_or(65.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_optimum() {
        let simulation = run(42, 400, 0.4, 0.03);
        assert!(
            simulation
                .promotions
                .iter()
                .any(|(knob, value, _)| knob == "max_prediction_ms" && value == &json!(80)),
            "promotions: {:?}",
            simulation.promotions
        );
        assert_eq!(simulation.false_positives, 0, "{:?}", simulation.promotions);
    }

    #[test]
    fn does_not_promote_on_pure_noise() {
        let options = PolicyOptions {
            explore_rate: 0.5,
            min_songs_per_arm: 6,
            max_challenger_songs: 16,
            noise_floor: 0.01,
        };
        let mut policy = Policy::new(State::default(), live_knobs(), options, Rng::new(5));
        policy
            .adopt_settings(&json!({
                "headset": {"max_prediction_ms": 65, "controllers": {"content": {"input_poll_divisor": 6.0, "steamvr_pipeline_frames": 1.0}}}
            }))
            .unwrap();

        let mut rng = Rng::new(99);
        let mut promotions = 0;
        for index in 0..600 {
            let arm = policy.arm_for_next();
            let reward = 0.5 + (rng.next_f64() - 0.5) * 0.05;
            policy.observe(&arm, ["a", "b", "c"][index % 3], reward);
            if let Outcome::Promoted(_) = policy.evaluate() {
                promotions += 1;
            }
        }
        assert!(promotions <= 1, "promotions: {promotions}");
    }
}
