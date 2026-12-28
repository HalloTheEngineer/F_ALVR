mod body;
mod eye_gaze;
mod face;
mod vmc;

pub use body::*;
pub use face::*;
pub use vmc::*;

use crate::{
    ConnectionContext, SESSION_MANAGER, ServerCoreEvent,
    connection::STREAMING_RECV_TIMEOUT,
    hand_gestures::{self, HAND_GESTURE_BUTTON_SET, HandGestureManager},
    input_mapping::ButtonMappingManager,
};
use alvr_common::{
    ConnectionError, DEVICE_ID_TO_PATH, DeviceMotion, Pose, ViewParams,
    glam::{Quat, Vec3},
    inputs as inp, unix_timestamp_ms, warn,
};
use alvr_events::{EventType, TrackingEvent};
use alvr_packets::{Haptics, TrackingData};
use alvr_session::{
    BodyTrackingConfig, HeadsetConfig, PredictionMode, RecenteringMode, Settings, VMCConfig,
    settings_schema::Switch,
};
use alvr_sockets::StreamReceiver;
use serde_json::json;

use eye_gaze::EyeGazeReceiver;
use std::{
    cmp::Ordering,
    collections::{HashMap, VecDeque},
    f32::consts::PI,
    time::{Duration, Instant},
};

const DEG_TO_RAD: f32 = PI / 180.0;

#[derive(Debug)]
pub enum HandType {
    Left = 0,
    Right = 1,
}

// todo: Move this struct to Settings and use it for every tracked device
#[derive(Default)]
struct MotionConfig {
    // Position offset applied after rotation offset
    pose_offset: Pose,
    linear_velocity_cutoff: f32,
    angular_velocity_cutoff: f32,
}

pub struct TrackingManager {
    last_head_pose: Pose,             // client's reference space
    inverse_recentering_origin: Pose, // client's reference space
    device_motions_history: HashMap<u64, VecDeque<(Duration, DeviceMotion)>>,
    hand_skeletons_history: [VecDeque<(Duration, [Pose; 26])>; 2],
    combined_eye_gaze_history: VecDeque<(Duration, Option<Quat>)>,
    max_history_size: usize,
}

impl TrackingManager {
    pub fn new(max_history_size: usize) -> TrackingManager {
        TrackingManager {
            last_head_pose: Pose::IDENTITY,
            inverse_recentering_origin: Pose::IDENTITY,
            device_motions_history: HashMap::new(),
            hand_skeletons_history: [VecDeque::new(), VecDeque::new()],
            combined_eye_gaze_history: VecDeque::new(),
            max_history_size,
        }
    }

    pub fn recenter(&mut self, recentering_mode: &RecenteringMode) {
        let position = match recentering_mode {
            RecenteringMode::Stage => Vec3::ZERO,
            RecenteringMode::LocalFloor => {
                let mut pos = self.last_head_pose.position;
                pos.y = 0.0;

                pos
            }
            RecenteringMode::Local { view_height } | RecenteringMode::Tilted { view_height } => {
                self.last_head_pose.position - Vec3::new(0.0, *view_height, 0.0)
            }
        };

        let orientation = match recentering_mode {
            RecenteringMode::Stage => Quat::IDENTITY,
            RecenteringMode::LocalFloor | RecenteringMode::Local { .. } => {
                let mut rot = self.last_head_pose.orientation;
                // extract yaw rotation
                rot.x = 0.0;
                rot.z = 0.0;
                rot = rot.normalize();

                rot
            }
            RecenteringMode::Tilted { .. } => self.last_head_pose.orientation,
        };

        self.inverse_recentering_origin = Pose {
            position,
            orientation,
        }
        .inverse();
    }

    pub fn recenter_pose(&self, pose: Pose) -> Pose {
        self.inverse_recentering_origin * pose
    }

    pub fn recenter_motion(&self, motion: DeviceMotion) -> DeviceMotion {
        self.inverse_recentering_origin * motion
    }

    // Performs all kinds of tracking transformations, driven by settings.
    pub fn report_device_motions(
        &mut self,
        headset_config: &HeadsetConfig,
        timestamp: Duration,
        device_motions: &[(u64, DeviceMotion)],
    ) {
        let mut device_motion_configs = HashMap::new();
        device_motion_configs.insert(*inp::HEAD_ID, MotionConfig::default());
        device_motion_configs.extend([
            (*inp::BODY_CHEST_ID, MotionConfig::default()),
            (*inp::BODY_HIPS_ID, MotionConfig::default()),
            (*inp::BODY_LEFT_ELBOW_ID, MotionConfig::default()),
            (*inp::BODY_RIGHT_ELBOW_ID, MotionConfig::default()),
            (*inp::BODY_LEFT_KNEE_ID, MotionConfig::default()),
            (*inp::BODY_LEFT_FOOT_ID, MotionConfig::default()),
            (*inp::BODY_RIGHT_KNEE_ID, MotionConfig::default()),
            (*inp::BODY_RIGHT_FOOT_ID, MotionConfig::default()),
        ]);

        if let Switch::Enabled(controllers) = &headset_config.controllers {
            device_motion_configs.insert(
                *inp::HAND_LEFT_ID,
                MotionConfig {
                    pose_offset: Pose::IDENTITY,
                    linear_velocity_cutoff: controllers.linear_velocity_cutoff,
                    angular_velocity_cutoff: controllers.angular_velocity_cutoff * DEG_TO_RAD,
                },
            );

            device_motion_configs.insert(
                *inp::HAND_RIGHT_ID,
                MotionConfig {
                    pose_offset: Pose::IDENTITY,
                    linear_velocity_cutoff: controllers.linear_velocity_cutoff,
                    angular_velocity_cutoff: controllers.angular_velocity_cutoff * DEG_TO_RAD,
                },
            );
        }

        for &(device_id, mut motion) in device_motions {
            if device_id == *inp::HEAD_ID {
                self.last_head_pose = motion.pose;
            }

            if let Some(config) = device_motion_configs.get(&device_id) {
                motion = self.recenter_motion(motion);

                motion.pose = motion.pose * config.pose_offset;

                fn cutoff(v: Vec3, threshold: f32) -> Vec3 {
                    if v.length_squared() > threshold * threshold {
                        v
                    } else {
                        Vec3::ZERO
                    }
                }

                motion.linear_velocity =
                    cutoff(motion.linear_velocity, config.linear_velocity_cutoff);
                motion.angular_velocity =
                    cutoff(motion.angular_velocity, config.angular_velocity_cutoff);
            }

            if let Some(motions) = self.device_motions_history.get_mut(&device_id) {
                motions.push_front((timestamp, motion));

                if motions.len() > self.max_history_size {
                    motions.pop_back();
                }
            } else {
                self.device_motions_history
                    .insert(device_id, VecDeque::from(vec![(timestamp, motion)]));
            }
        }
    }

    // If the exact sample_timestamp is not found, use the closest one if it's not older. This makes
    // sure that we return None if there is no newer sample and always return Some otherwise.
    // When sample_interpolation is enabled and an older sample also exists, the motion is
    // interpolated between the two.
    pub fn get_device_motion(
        &self,
        device_id: u64,
        sample_timestamp: Duration,
        sample_interpolation: bool,
    ) -> Option<DeviceMotion> {
        let motions = self.device_motions_history.get(&device_id)?;

        // Note: we are iterating from most recent to oldest
        let mut closest_newer: Option<(&Duration, &DeviceMotion)> = None;
        let mut closest_older: Option<(&Duration, &DeviceMotion)> = None;

        for (ts, motion) in motions {
            if closest_newer.is_none() {
                match ts.cmp(&sample_timestamp) {
                    Ordering::Equal => return Some(*motion),
                    Ordering::Greater => closest_newer = Some((ts, motion)),
                    // No newer sample exists: cannot return anything
                    Ordering::Less => return None,
                }
            } else {
                closest_older = Some((ts, motion));
                break;
            }
        }

        let (newer_ts, newer_motion) = closest_newer?;
        if sample_interpolation && let Some((older_ts, older_motion)) = closest_older {
            return Some(interpolate_motion(
                older_motion,
                newer_motion,
                *older_ts,
                *newer_ts,
                sample_timestamp,
            ));
        }

        Some(*newer_motion)
    }

    // Predicts the motion of device_id from sample_timestamp to target_timestamp, using the
    // prediction mode in prediction_mode. The Quadratic mode takes the angular and linear
    // acceleration into account, estimated from the two closest samples.
    pub fn get_extrapolated_device_motion(
        &self,
        device_id: u64,
        sample_timestamp: Duration,
        target_timestamp: Duration,
        prediction_mode: PredictionMode,
        sample_interpolation: bool,
    ) -> Option<DeviceMotion> {
        let motion = self.get_device_motion(device_id, sample_timestamp, sample_interpolation)?;

        match prediction_mode {
            PredictionMode::Linear => Some(motion.predict(sample_timestamp, target_timestamp)),
            PredictionMode::Quadratic => {
                let motions = self.device_motions_history.get(&device_id)?;

                let Some((reference_timestamp, reference_motion)) =
                    find_acceleration_reference(motions, sample_timestamp)
                else {
                    return Some(motion.predict(sample_timestamp, target_timestamp));
                };

                let reference_dt_s = sample_timestamp
                    .saturating_sub(reference_timestamp)
                    .as_secs_f32();
                let delta_time_s = target_timestamp
                    .saturating_sub(sample_timestamp)
                    .as_secs_f32();

                Some(
                    quadratic_predict(&motion, &reference_motion, reference_dt_s, delta_time_s)
                        .unwrap_or_else(|| motion.predict(sample_timestamp, target_timestamp)),
                )
            }
        }
    }

    pub fn report_hand_skeleton(
        &mut self,
        hand_type: HandType,
        timestamp: Duration,
        mut skeleton: [Pose; 26],
    ) {
        for pose in &mut skeleton {
            *pose = self.recenter_pose(*pose);
        }

        let skeleton_history = &mut self.hand_skeletons_history[hand_type as usize];

        skeleton_history.push_back((timestamp, skeleton));

        if skeleton_history.len() > self.max_history_size {
            skeleton_history.pop_front();
        }
    }

    pub fn get_hand_skeleton(
        &self,
        hand_type: HandType,
        sample_timestamp: Duration,
    ) -> Option<&[Pose; 26]> {
        self.hand_skeletons_history[hand_type as usize]
            .iter()
            .find(|(timestamp, _)| *timestamp == sample_timestamp)
            .map(|(_, skeleton)| skeleton)
    }

    pub fn report_combined_eye_gaze(&mut self, timestamp: Duration, gaze: Option<Quat>) {
        self.combined_eye_gaze_history.push_back((timestamp, gaze));

        if self.combined_eye_gaze_history.len() > self.max_history_size {
            self.combined_eye_gaze_history.pop_front();
        }
    }

    pub fn get_combined_eye_gaze(&self, sample_timestamp: Duration) -> Option<Quat> {
        // Use the first retained sample for an exact timestamp, including missing gaze.
        self.combined_eye_gaze_history
            .iter()
            .find(|(timestamp, _)| *timestamp == sample_timestamp)
            .and_then(|(_, gaze)| *gaze)
    }

    pub fn unrecenter_view_params(&self, view_params: &mut [ViewParams; 2]) {
        for params in view_params {
            params.pose = self.inverse_recentering_origin.inverse() * params.pose;
        }
    }
}

fn interpolate_motion(
    older_motion: &DeviceMotion,
    newer_motion: &DeviceMotion,
    older_timestamp: Duration,
    newer_timestamp: Duration,
    timestamp: Duration,
) -> DeviceMotion {
    let total_s = newer_timestamp
        .saturating_sub(older_timestamp)
        .as_secs_f32();
    if total_s <= 0.0 {
        return *newer_motion;
    }

    let alpha = (timestamp.saturating_sub(older_timestamp).as_secs_f32() / total_s).clamp(0.0, 1.0);

    DeviceMotion {
        pose: Pose {
            position: older_motion
                .pose
                .position
                .lerp(newer_motion.pose.position, alpha),
            orientation: older_motion
                .pose
                .orientation
                .slerp(newer_motion.pose.orientation, alpha),
        },
        linear_velocity: older_motion
            .linear_velocity
            .lerp(newer_motion.linear_velocity, alpha),
        angular_velocity: older_motion
            .angular_velocity
            .lerp(newer_motion.angular_velocity, alpha),
    }
}

// Acceleration for the quadratic predictor is estimated over a window long enough that velocity
// noise does not dominate the estimate.
const ACCEL_WINDOW: Duration = Duration::from_millis(20);
const MIN_ACCEL_BASELINE: Duration = Duration::from_millis(4);
const MAX_ANGULAR_ACCEL: f32 = 200.0; // rad/s²
const MAX_LINEAR_ACCEL: f32 = 200.0; // m/s²

// Picks the sample closest to (but not newer than) sample_timestamp - ACCEL_WINDOW. The history
// is ordered from most recent to oldest. Without enough history, falls back to the oldest sample.
fn find_acceleration_reference(
    motions: &VecDeque<(Duration, DeviceMotion)>,
    sample_timestamp: Duration,
) -> Option<(Duration, DeviceMotion)> {
    let cutoff = sample_timestamp.saturating_sub(ACCEL_WINDOW);

    if let Some((timestamp, motion)) = motions.iter().find(|(timestamp, _)| *timestamp <= cutoff) {
        return Some((*timestamp, *motion));
    }

    motions
        .back()
        .filter(|(timestamp, _)| *timestamp < sample_timestamp)
        .map(|(timestamp, motion)| (*timestamp, *motion))
}

// Extrapolates the motion from sample_timestamp to target_timestamp, adding the quadratic term
// 0.5 * acceleration * dt^2 estimated against reference_motion. Returns None when the reference
// baseline is too short to give a meaningful acceleration.
fn quadratic_predict(
    motion: &DeviceMotion,
    reference_motion: &DeviceMotion,
    reference_dt_s: f32,
    delta_time_s: f32,
) -> Option<DeviceMotion> {
    if reference_dt_s < MIN_ACCEL_BASELINE.as_secs_f32() || delta_time_s <= 0.0 {
        return None;
    }

    let angular_accel =
        ((motion.angular_velocity - reference_motion.angular_velocity) / reference_dt_s).clamp(
            Vec3::splat(-MAX_ANGULAR_ACCEL),
            Vec3::splat(MAX_ANGULAR_ACCEL),
        );
    let linear_accel =
        ((motion.linear_velocity - reference_motion.linear_velocity) / reference_dt_s).clamp(
            Vec3::splat(-MAX_LINEAR_ACCEL),
            Vec3::splat(MAX_LINEAR_ACCEL),
        );

    let half_delta_squared = 0.5 * delta_time_s * delta_time_s;
    let delta_orientation = Quat::from_scaled_axis(
        motion.angular_velocity * delta_time_s + angular_accel * half_delta_squared,
    );

    Some(DeviceMotion {
        pose: Pose {
            orientation: delta_orientation * motion.pose.orientation,
            position: motion.pose.position
                + motion.linear_velocity * delta_time_s
                + linear_accel * half_delta_squared,
        },
        // Keep the measured velocities: SteamVR extrapolates the submitted pose using them, so
        // adding the acceleration term here would count it twice.
        linear_velocity: motion.linear_velocity,
        angular_velocity: motion.angular_velocity,
    })
}

pub fn tracking_loop(
    ctx: &ConnectionContext,
    initial_settings: Settings,
    mut tracking_receiver: StreamReceiver<TrackingData>,
    is_streaming: impl Fn() -> bool,
) {
    let mut hand_gesture_manager = HandGestureManager::new();

    let mut gestures_button_mapping_manager =
        initial_settings
            .headset
            .controllers
            .as_option()
            .map(|config| {
                ButtonMappingManager::new_automatic(
                    &HAND_GESTURE_BUTTON_SET,
                    &config.emulation_mode,
                    &config.button_mapping_config,
                )
            });

    let eye_tracking_osc_port = initial_settings
        .headset
        .face_tracking
        .as_option()
        .and_then(|config| config.eye_tracking_osc_override.as_option())
        .map(|config| config.port);
    let mut eye_gaze_receiver = eye_tracking_osc_port.and_then(|port| {
        EyeGazeReceiver::new(port)
            .inspect_err(|error| warn!("Failed to bind external gaze OSC port {port}: {error}"))
            .ok()
    });

    let mut face_tracking_sink = initial_settings
        .headset
        .face_tracking
        .into_option()
        .and_then(|config| config.sink.social_presence.into_option())
        .and_then(|config| {
            FaceTrackingSink::new(config, initial_settings.connection.osc_local_port)
                .inspect_err(|error| warn!("Failed to initialize social presence sink: {error}"))
                .ok()
        });

    let mut body_tracking_sink = initial_settings
        .headset
        .body_tracking
        .into_option()
        .and_then(|config| {
            BodyTrackingSink::new(config.sink, initial_settings.connection.osc_local_port).ok()
        });

    let mut vmc_sink = initial_settings
        .headset
        .vmc
        .into_option()
        .and_then(|config| VMCSink::new(config).ok());

    let mut last_recv_instant: Option<Instant> = None;
    let mut last_poll_timestamp: Option<Duration> = None;
    let mut last_resistance_haptic_instant: [Option<Instant>; 2] = [None, None];

    while is_streaming() {
        let data = match tracking_receiver.recv(STREAMING_RECV_TIMEOUT) {
            Ok(tracking) => tracking,
            Err(ConnectionError::TryAgain(_)) => continue,
            Err(ConnectionError::Other(_)) => return,
        };
        let Ok(mut tracking) = data.get_header() else {
            return;
        };

        let timestamp = tracking.poll_timestamp;

        if let Some(logger) = &*ctx.telemetry_logger.lock() {
            let recv_instant = Instant::now();
            let interarrival_us = last_recv_instant
                .map(|prev| recv_instant.saturating_duration_since(prev).as_micros());
            let poll_delta_us =
                last_poll_timestamp.map(|prev| timestamp.saturating_sub(prev).as_micros());
            last_recv_instant = Some(recv_instant);
            last_poll_timestamp = Some(timestamp);

            logger.log(
                json!({
                    "type": "tracking_received",
                    "unix_ms": unix_timestamp_ms(),
                    "poll_ts_us": timestamp.as_micros(),
                    "interarrival_us": interarrival_us,
                    "poll_delta_us": poll_delta_us,
                })
                .to_string(),
            );
        }

        if eye_tracking_osc_port.is_some() {
            // Select one eye input before foveation and social output consume it. Do not fall
            // back to headset eyes when OSC input is missing, invalid or unavailable.
            tracking.face.eyes_social = [None; 2];
            tracking.face.eyes_combined = if let Some(receiver) = &mut eye_gaze_receiver {
                match receiver.receive(timestamp) {
                    Ok(gaze) => gaze,
                    Err(error) => {
                        warn!("External gaze OSC receiver stopped: {error}");
                        eye_gaze_receiver = None;

                        None
                    }
                }
            } else {
                None
            };
        }

        if let Some(stats) = &mut *ctx.statistics_manager.write() {
            stats.report_tracking_received(timestamp);
        }

        let controllers_config = {
            let data_lock = SESSION_MANAGER.read();
            data_lock
                .settings()
                .headset
                .controllers
                .clone()
                .into_option()
        };

        let device_motion_keys;
        {
            let mut tracking_manager_lock = ctx.tracking_manager.write();
            let session_manager_lock = SESSION_MANAGER.read();
            let headset_config = &session_manager_lock.settings().headset;

            tracking.device_motions.extend_from_slice(
                &body::get_default_body_trackers_from_detached_controllers(
                    &tracking.device_motions,
                ),
            );
            tracking.device_motions.extend_from_slice(
                &body::get_default_body_trackers_from_motion_trackers_bd(&tracking.device_motions),
            );
            if let Some(skeleton) = &tracking.body {
                tracking
                    .device_motions
                    .extend_from_slice(&body::extract_default_trackers(skeleton));
            }

            device_motion_keys = tracking
                .device_motions
                .iter()
                .map(|(id, _)| *id)
                .collect::<Vec<_>>();

            let velocity_multiplier = session_manager_lock.settings().extra.velocities_multiplier;
            tracking.device_motions.iter_mut().for_each(|(_, motion)| {
                motion.linear_velocity *= velocity_multiplier;
                motion.angular_velocity *= velocity_multiplier;
            });

            tracking_manager_lock.report_device_motions(
                headset_config,
                timestamp,
                &tracking.device_motions,
            );

            if let Some(skeleton) = tracking.hand_skeletons[0] {
                tracking_manager_lock.report_hand_skeleton(HandType::Left, timestamp, skeleton);
            }
            if let Some(skeleton) = tracking.hand_skeletons[1] {
                tracking_manager_lock.report_hand_skeleton(HandType::Right, timestamp, skeleton);
            }

            // Saber resistance: haptic cue that grows with the deviation of the controller up
            // axis from vertical. Silenced while swinging fast, so it only acts as a positioning
            // cue between swings.
            if let Some(controllers) = &controllers_config
                && let Switch::Enabled(resistance) = &controllers.saber_resistance
            {
                const PULSE_INTERVAL: Duration = Duration::from_millis(50);
                const MAX_DEVIATION: f32 = 60.0;
                const PULSE_FREQUENCY: f32 = 90.0;
                const MAX_AMPLITUDE: f32 = 0.5;
                let now = Instant::now();

                for (hand_idx, device_id) in
                    [(0usize, *inp::HAND_LEFT_ID), (1usize, *inp::HAND_RIGHT_ID)]
                {
                    if last_resistance_haptic_instant[hand_idx].is_some_and(|instant| {
                        now.saturating_duration_since(instant) < PULSE_INTERVAL
                    }) {
                        continue;
                    }

                    let Some(motion) =
                        tracking_manager_lock.get_device_motion(device_id, timestamp, false)
                    else {
                        continue;
                    };

                    let angular_velocity_deg_s = motion.angular_velocity.length() / DEG_TO_RAD;
                    if angular_velocity_deg_s >= resistance.velocity_gate_deg_s {
                        continue;
                    }

                    let up_axis = motion.pose.orientation * Vec3::Y;
                    let deviation_deg = up_axis.angle_between(Vec3::Y).to_degrees();
                    if deviation_deg <= resistance.deadzone_deg {
                        continue;
                    }

                    let ramp =
                        ((deviation_deg - resistance.deadzone_deg) / MAX_DEVIATION).clamp(0.0, 1.0);
                    let amplitude = resistance.strength * ramp * MAX_AMPLITUDE;

                    if let Some(sender) = &mut *ctx.haptics_sender.lock() {
                        sender
                            .send_header(&Haptics {
                                device_id,
                                duration: PULSE_INTERVAL,
                                frequency: PULSE_FREQUENCY,
                                amplitude,
                            })
                            .ok();
                        last_resistance_haptic_instant[hand_idx] = Some(now);
                    }
                }
            }

            tracking_manager_lock.report_combined_eye_gaze(timestamp, tracking.face.eyes_combined);

            if let Some(sink) = &mut face_tracking_sink {
                sink.send_tracking(&tracking.face);
            }

            if session_manager_lock.settings().extra.logging.log_tracking {
                let device_motions = device_motion_keys
                    .iter()
                    .filter_map(move |id| {
                        Some((
                            (*DEVICE_ID_TO_PATH.get(id)?).into(),
                            tracking_manager_lock
                                .get_device_motion(*id, timestamp, false)
                                .unwrap(),
                        ))
                    })
                    .collect::<Vec<(String, DeviceMotion)>>();

                alvr_events::send_event(EventType::Tracking(Box::new(TrackingEvent {
                    device_motions,
                    hand_skeletons: tracking.hand_skeletons,
                    face: tracking.face,
                })))
            }
        };

        // Handle hand gestures
        if let (Some(gestures_config), Some(gestures_button_mapping_manager)) = (
            controllers_config
                .as_ref()
                .and_then(|c| c.hand_tracking_interaction.as_option()),
            &mut gestures_button_mapping_manager,
        ) {
            if !device_motion_keys.contains(&*inp::HAND_LEFT_ID)
                && let Some(hand_skeleton) = tracking.hand_skeletons[0]
            {
                ctx.events_sender
                    .send(ServerCoreEvent::Buttons(
                        hand_gestures::trigger_hand_gesture_actions(
                            gestures_button_mapping_manager,
                            *inp::HAND_LEFT_ID,
                            &hand_gesture_manager.get_active_gestures(
                                &hand_skeleton,
                                gestures_config,
                                *inp::HAND_LEFT_ID,
                            ),
                            gestures_config.only_touch,
                        ),
                    ))
                    .ok();
            }
            if !device_motion_keys.contains(&*inp::HAND_RIGHT_ID)
                && let Some(hand_skeleton) = tracking.hand_skeletons[1]
            {
                ctx.events_sender
                    .send(ServerCoreEvent::Buttons(
                        hand_gestures::trigger_hand_gesture_actions(
                            gestures_button_mapping_manager,
                            *inp::HAND_RIGHT_ID,
                            &hand_gesture_manager.get_active_gestures(
                                &hand_skeleton,
                                gestures_config,
                                *inp::HAND_RIGHT_ID,
                            ),
                            gestures_config.only_touch,
                        ),
                    ))
                    .ok();
            }
        }

        ctx.events_sender
            .send(ServerCoreEvent::Tracking {
                poll_timestamp: tracking.poll_timestamp,
            })
            .ok();

        let publish_vmc = matches!(
            SESSION_MANAGER.read().settings().headset.vmc,
            Switch::Enabled(VMCConfig { publish: true, .. })
        );
        if publish_vmc {
            let orientation_correction = matches!(
                SESSION_MANAGER.read().settings().headset.vmc,
                Switch::Enabled(VMCConfig {
                    orientation_correction: true,
                    ..
                })
            );

            if let Some(sink) = &mut vmc_sink {
                let tracking_manager_lock = ctx.tracking_manager.read();
                let device_motions = device_motion_keys
                    .iter()
                    .map(move |id| {
                        (
                            *id,
                            tracking_manager_lock
                                .get_device_motion(*id, timestamp, false)
                                .unwrap(),
                        )
                    })
                    .collect::<Vec<(u64, DeviceMotion)>>();

                if let Some(skeleton) = tracking.hand_skeletons[0] {
                    sink.send_hand_tracking(HandType::Left, &skeleton, orientation_correction);
                }
                if let Some(skeleton) = tracking.hand_skeletons[1] {
                    sink.send_hand_tracking(HandType::Right, &skeleton, orientation_correction);
                }
                sink.send_tracking(&device_motions, orientation_correction);
            }
        }

        let track_body = matches!(
            SESSION_MANAGER.read().settings().headset.body_tracking,
            Switch::Enabled(BodyTrackingConfig { tracked: true, .. })
        );
        if track_body && let Some(sink) = &mut body_tracking_sink {
            let tracking_manager_lock = ctx.tracking_manager.read();
            let device_motions = device_motion_keys
                .iter()
                .map(move |id| {
                    (
                        *id,
                        tracking_manager_lock
                            .get_device_motion(*id, timestamp, false)
                            .unwrap(),
                    )
                })
                .collect::<Vec<_>>();
            sink.send_tracking(&device_motions);
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;

    fn motion_with_velocity(angular_velocity: Vec3, linear_velocity: Vec3) -> DeviceMotion {
        DeviceMotion {
            pose: Pose {
                position: Vec3::new(1.0, 2.0, 0.5),
                orientation: Quat::from_rotation_y(0.3),
            },
            linear_velocity,
            angular_velocity,
        }
    }

    #[test]
    fn quadratic_matches_linear_without_acceleration() {
        let motion = motion_with_velocity(Vec3::new(1.0, -2.0, 0.5), Vec3::new(0.1, 0.0, -0.2));
        let quadratic = quadratic_predict(&motion, &motion, 0.02, 0.03).unwrap();
        let linear = motion.predict(Duration::ZERO, Duration::from_secs_f32(0.03));

        assert!((quadratic.pose.position - linear.pose.position).length() < 1e-6);
        assert!(
            (quadratic.pose.orientation.to_scaled_axis()
                - linear.pose.orientation.to_scaled_axis())
            .length()
                < 1e-6
        );
    }

    #[test]
    fn quadratic_adds_half_a_t_squared() {
        let motion = motion_with_velocity(Vec3::new(0.0, 4.0, 0.0), Vec3::new(2.0, 0.0, 0.0));
        let reference = motion_with_velocity(Vec3::ZERO, Vec3::ZERO);
        let reference_dt = 0.02;
        let delta = 0.1;

        let result = quadratic_predict(&motion, &reference, reference_dt, delta).unwrap();

        // angular accel = 4 / 0.02 = 200 rad/s² (exactly the clamp)
        let expected_angle = 4.0 * delta + 0.5 * MAX_ANGULAR_ACCEL * delta * delta;
        let delta_rotation = result.pose.orientation * motion.pose.orientation.inverse();
        assert!((delta_rotation.to_scaled_axis().length() - expected_angle).abs() < 1e-4);

        // linear accel = 2 / 0.02 = 100 m/s²
        let expected_x = 1.0 + 2.0 * delta + 0.5 * 100.0 * delta * delta;
        assert!((result.pose.position.x - expected_x).abs() < 1e-4);

        // Velocities stay untouched (SteamVR extrapolates with them)
        assert_eq!(result.linear_velocity, motion.linear_velocity);
        assert_eq!(result.angular_velocity, motion.angular_velocity);
    }

    #[test]
    fn quadratic_clamps_acceleration() {
        let motion = motion_with_velocity(Vec3::new(0.0, 100.0, 0.0), Vec3::new(500.0, 0.0, 0.0));
        let reference = motion_with_velocity(Vec3::ZERO, Vec3::ZERO);
        let delta = 0.01;

        let result = quadratic_predict(&motion, &reference, 0.02, delta).unwrap();

        // Raw accel would be 5000 rad/s² and 25000 m/s², both clamped
        let max_angle = 100.0 * delta + 0.5 * MAX_ANGULAR_ACCEL * delta * delta;
        let delta_rotation = result.pose.orientation * motion.pose.orientation.inverse();
        assert!(delta_rotation.to_scaled_axis().length() <= max_angle + 1e-4);
        let max_x = 1.0 + 500.0 * delta + 0.5 * MAX_LINEAR_ACCEL * delta * delta;
        assert!(result.pose.position.x <= max_x + 1e-4);
    }

    #[test]
    fn short_baseline_falls_back_to_linear() {
        let motion = motion_with_velocity(Vec3::new(1.0, 0.0, 0.0), Vec3::ZERO);
        assert!(quadratic_predict(&motion, &motion, 0.001, 0.03).is_none());
        assert!(quadratic_predict(&motion, &motion, 0.02, 0.0).is_none());
    }

    #[test]
    fn acceleration_reference_spans_window() {
        let base = Duration::from_millis(1000);
        let mut motions: VecDeque<(Duration, DeviceMotion)> = VecDeque::new();
        // Newest samples are pushed to the front
        for offset_ms in [0u64, 3, 6, 23, 26] {
            motions.push_front((
                base + Duration::from_millis(offset_ms),
                motion_with_velocity(Vec3::ZERO, Vec3::ZERO),
            ));
        }

        let sample = base + Duration::from_millis(26);
        let (timestamp, _) = find_acceleration_reference(&motions, sample).unwrap();
        assert_eq!(timestamp, base + Duration::from_millis(6));

        // Not enough history: falls back to the oldest sample
        motions.truncate(2); // keeps 26 and 23
        let (timestamp, _) = find_acceleration_reference(&motions, sample).unwrap();
        assert_eq!(timestamp, base + Duration::from_millis(23));
    }
}
