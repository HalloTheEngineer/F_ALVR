use crate::{FfiDeviceMotion, FfiFov, FfiPose, FfiQuat, FfiViewParams};
use alvr_common::{
    DeviceMotion, Fov, HAND_LEFT_ID, HAND_RIGHT_ID, Pose, ViewParams,
    glam::{EulerRot, Quat, Vec3},
};
use alvr_session::ControllersConfig;
use std::f32::consts::PI;

const DEG_TO_RAD: f32 = PI / 180.0;

fn to_ffi_fov(fov: Fov) -> FfiFov {
    FfiFov {
        left: fov.left,
        right: fov.right,
        up: fov.up,
        down: fov.down,
    }
}

fn to_ffi_quat(quat: Quat) -> FfiQuat {
    FfiQuat {
        x: quat.x,
        y: quat.y,
        z: quat.z,
        w: quat.w,
    }
}

fn to_ffi_pose(pose: Pose) -> FfiPose {
    FfiPose {
        orientation: to_ffi_quat(pose.orientation),
        position: pose.position.to_array(),
    }
}

pub fn to_ffi_motion(device_id: u64, motion: DeviceMotion) -> FfiDeviceMotion {
    FfiDeviceMotion {
        deviceID: device_id,
        pose: to_ffi_pose(motion.pose),
        linearVelocity: motion.linear_velocity.to_array(),
        angularVelocity: motion.angular_velocity.to_array(),
    }
}

pub fn to_ffi_view_params(params: ViewParams) -> FfiViewParams {
    FfiViewParams {
        pose: to_ffi_pose(params.pose),
        fov: to_ffi_fov(params.fov),
    }
}

// Apply controller offsets workarounds for SteamVR
pub fn offset_controller_motion(
    config: &ControllersConfig,
    device_id: u64,
    motion: DeviceMotion,
) -> DeviceMotion {
    let t = config.left_controller_position_offset;
    let r = config.left_controller_rotation_offset;

    let pose_offset = if device_id == *HAND_LEFT_ID {
        Pose {
            orientation: Quat::from_euler(
                EulerRot::XYZ,
                r[0] * DEG_TO_RAD,
                r[1] * DEG_TO_RAD,
                r[2] * DEG_TO_RAD,
            ),
            position: Vec3::new(t[0], t[1], t[2]),
        }
    } else if device_id == *HAND_RIGHT_ID {
        Pose {
            orientation: Quat::from_euler(
                EulerRot::XYZ,
                r[0] * DEG_TO_RAD,
                -r[1] * DEG_TO_RAD,
                -r[2] * DEG_TO_RAD,
            ),
            position: Vec3::new(-t[0], t[1], t[2]),
        }
    } else {
        panic!("device_id is not associated to a controller");
    };

    DeviceMotion {
        pose: motion.pose * pose_offset,
        linear_velocity: motion.linear_velocity
            + motion
                .angular_velocity
                .cross(motion.pose.orientation * pose_offset.position),
        angular_velocity: motion.pose.orientation.conjugate() * motion.angular_velocity,
    }
}
